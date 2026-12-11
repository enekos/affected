//! What in a source file can run: statements, functions, branch arms and the lines they span.
//!
//! Coverage data says how often something ran. This says what could have run, so a line
//! that no report mentions is told apart from a line that is a comment, a type or a
//! continuation of an uncovered statement.

use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrowFunctionBody, ArrowFunctionExpression, BindingPattern, Class, ClassType, ConditionalExpression, Declaration,
    ExportDefaultDeclarationKind, Expression, Function, IfStatement, LogicalExpression, MethodDefinition,
    ModuleDeclaration, ObjectMethodKind, ObjectMethodProperty, ObjectProperty, PropertyDefinition, PropertyKey,
    Statement, StaticBlock, SwitchStatement, TSAsExpression, TSSatisfiesExpression, TSTypeAnnotation, TSTypeAssertion,
    TSTypeParameterDeclaration, TSTypeParameterInstantiation, VariableDeclarator,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::scope::ScopeFlags;

use crate::text::{LineIndex, NONE, to_u32, utf16_len, utf16_offsets};

/// A statement or a function: the smallest thing a line's coverage is read from.
#[derive(Debug)]
pub(crate) struct Unit {
    pub start: u32,
    pub end: u32,
    pub line: u32,
    /// The enclosing unit, or [`NONE`].
    pub parent: u32,
    /// Index into [`Syntax::functions`] for a function, [`NONE`] for a statement.
    pub function: u32,
    pub slot: u32,
}

#[derive(Debug)]
pub(crate) struct FunctionSite {
    pub name: Box<str>,
    pub line: u32,
    pub slot: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum BranchKind {
    If,
    Conditional,
    Logical,
    Switch,
}

impl BranchKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::If => "if",
            Self::Conditional => "cond-expr",
            Self::Logical => "binary-expr",
            Self::Switch => "switch",
        }
    }
}

/// Where an arm's count comes from.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ArmHits {
    Slot(u32),
    /// An `if` without `else`: the runs of the statement that skipped the consequent.
    Rest {
        whole: u32,
        taken: u32,
    },
}

#[derive(Debug)]
pub(crate) struct Arm {
    pub line: u32,
    pub hits: ArmHits,
}

#[derive(Debug)]
pub(crate) struct BranchSite {
    pub kind: BranchKind,
    pub line: u32,
    pub arms: Vec<Arm>,
}

/// A position whose execution count answers for one slot.
#[derive(Debug)]
pub(crate) struct Probe {
    pub offset: u32,
    /// End of what the probe answers for: a source map may place it anywhere before this.
    pub bound: u32,
    /// UTF-16 offset, as V8 counts.
    pub offset16: u32,
    pub slot: u32,
}

#[derive(Debug)]
pub(crate) struct Syntax {
    /// False when the file is not JavaScript or TypeScript that oxc can read.
    pub parsed: bool,
    /// An `ignore file` comment excludes the whole file.
    pub ignore_file: bool,
    pub lines: LineIndex,
    pub utf16_len: u32,
    /// Per line: byte offset of its first code character, or [`NONE`] for blank and comment lines.
    pub first_code: Vec<u32>,
    /// Per line: the innermost unit it belongs to, or [`NONE`] when nothing on it runs.
    pub owner: Vec<u32>,
    /// Per line: the slot probing the line itself, or [`NONE`].
    pub line_slot: Vec<u32>,
    pub units: Vec<Unit>,
    pub functions: Vec<FunctionSite>,
    pub branches: Vec<BranchSite>,
    /// Sorted UTF-16 end offsets of functions and field initialisers, which V8 reports as ranges.
    pub function_ends: Vec<u32>,
    pub probes: Vec<Probe>,
    pub slots: usize,
}

impl Syntax {
    pub(crate) fn new(path: &Path, source: &str) -> Self {
        let lines = LineIndex::new(source);
        let source_type = SourceType::from_path(path).ok().filter(|_| !path.to_string_lossy().ends_with(".d.ts"));
        let allocator = Allocator::default();
        let parsed = source_type.map(|source_type| {
            Parser::new(&allocator, source, source_type)
                .with_options(ParseOptions { parse_regular_expression: false, ..ParseOptions::default() })
                .parse()
        });
        let parsed = parsed.filter(|parsed| !parsed.fatal_error);

        let mut collector = Collector::default();
        let mut comments = Vec::new();
        let mut hints = Vec::new();
        if let Some(parsed) = &parsed {
            for comment in &parsed.program.comments {
                comments.push((comment.span.start, comment.span.end));
                let text = source.get(comment.span.start as usize..comment.span.end as usize);
                if let Some(hint) = text.and_then(hint) {
                    hints.push((comment.span, hint));
                }
            }
            collector.visit_program(&parsed.program);
        }
        let first_code = code_starts(source, &lines, &comments);
        let ignored = Ignored::new(&hints, &mut collector, &lines);
        collector.build(source, lines, first_code, &ignored, parsed.is_some())
    }

    /// Whether anything on 1-based `line` can run.
    pub(crate) fn executable(&self, line: u32) -> bool {
        self.owner_of(line).is_some()
    }

    pub(crate) fn owner_of(&self, line: u32) -> Option<&Unit> {
        let owner = *self.owner.get(line.checked_sub(1)? as usize)?;
        self.units.get(owner as usize)
    }

    /// 0-based line and UTF-16 column of byte `offset`, as source maps count.
    pub(crate) fn position16(&self, source: &str, offset: u32) -> (u32, u32) {
        let line = self.lines.line_of(offset);
        let start = self.lines.start(line).unwrap_or(0);
        (line - 1, source.get(start as usize..offset as usize).map_or(0, utf16_len))
    }

    pub(crate) fn has_code(&self, line: u32) -> bool {
        line.checked_sub(1).and_then(|at| self.first_code.get(at as usize)).is_some_and(|offset| *offset != NONE)
    }
}

#[derive(Debug, Clone, Copy)]
enum Hint {
    /// `ignore next`: the next node, or the next `n` lines.
    Next(Option<u32>),
    If,
    Else,
    Start,
    Stop,
    File,
}

/// Reads an Istanbul, c8, V8 or `node:coverage` ignore comment.
fn hint(comment: &str) -> Option<Hint> {
    let text = comment.trim_start_matches(['/', '*', '!']).trim_end_matches(['*', '/']).trim();
    let (tool, rest) = text.split_once(char::is_whitespace)?;
    let mut words = rest.split_whitespace();
    match tool {
        "istanbul" | "c8" | "v8" => {
            if words.next()? != "ignore" {
                return None;
            }
            match words.next()? {
                "next" => Some(Hint::Next(words.next().and_then(|count| count.parse().ok()))),
                "if" => Some(Hint::If),
                "else" => Some(Hint::Else),
                "start" => Some(Hint::Start),
                "stop" | "end" => Some(Hint::Stop),
                "file" => Some(Hint::File),
                _ => None,
            }
        }
        "node:coverage" => match words.next()? {
            "disable" => Some(Hint::Start),
            "enable" => Some(Hint::Stop),
            "ignore" if words.next() == Some("next") => {
                Some(Hint::Next(Some(words.next().and_then(|count| count.parse().ok()).unwrap_or(1))))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Byte ranges an ignore comment takes out of the report.
struct Ignored {
    regions: Vec<(u32, u32)>,
    file: bool,
}

impl Ignored {
    fn new(hints: &[(Span, Hint)], collector: &mut Collector, lines: &LineIndex) -> Self {
        collector.units.sort_by_key(|unit| (unit.start, std::cmp::Reverse(unit.end)));
        let mut arms: Vec<(u32, u32)> =
            collector.branches.iter().flat_map(|branch| &branch.arms).map(|arm| (arm.start, arm.end)).collect();
        arms.sort_unstable();
        let mut regions = Vec::new();
        let mut file = false;
        let mut open = None;
        for (span, hint) in hints {
            let after = span.end;
            match hint {
                Hint::File => file = true,
                Hint::Start => open = open.or(Some(span.start)),
                Hint::Stop => regions.extend(open.take().map(|start| (start, span.end))),
                Hint::Next(Some(count)) => {
                    let line = lines.line_of(after);
                    let start = lines.range(line + 1).map(|range| range.0);
                    let end = lines.range(line.saturating_add(*count)).map_or(NONE, |range| range.1);
                    regions.extend(start.map(|start| (start, end)));
                }
                Hint::Next(None) => {
                    let unit = collector.units.get(collector.units.partition_point(|unit| unit.start < after));
                    let arm = arms.get(arms.partition_point(|arm| arm.0 < after));
                    let unit = unit.map(|unit| (unit.start, unit.end));
                    regions.extend(match (unit, arm.copied()) {
                        (Some(unit), Some(arm)) => Some(if arm.0 < unit.0 { arm } else { unit }),
                        (unit, arm) => unit.or(arm),
                    });
                }
                Hint::If | Hint::Else => {
                    let branch = collector
                        .branches
                        .iter()
                        .filter(|branch| branch.kind == BranchKind::If && branch.start >= after)
                        .min_by_key(|branch| branch.start);
                    let arm = branch.and_then(|branch| branch.arms.get(usize::from(matches!(hint, Hint::Else))));
                    regions.extend(arm.filter(|arm| arm.end > arm.start).map(|arm| (arm.start, arm.end)));
                }
            }
        }
        regions.extend(open.map(|start| (start, NONE)));
        regions.sort_unstable();
        Self { regions, file }
    }

    fn contains(&self, offset: u32) -> bool {
        self.regions.iter().any(|region| region.0 <= offset && offset < region.1)
    }
}

/// Per line, the byte offset of the first character that is neither whitespace nor comment.
fn code_starts(source: &str, lines: &LineIndex, comments: &[(u32, u32)]) -> Vec<u32> {
    let bytes = source.as_bytes();
    let bom = if source.starts_with('\u{feff}') { 3 } else { 0 };
    let mut next = 0;
    (1..=lines.count())
        .map(|line| {
            let Some((start, end)) = lines.range(line) else { return NONE };
            let mut at = start.max(bom);
            loop {
                while at < end && bytes.get(at as usize).is_some_and(u8::is_ascii_whitespace) {
                    at += 1;
                }
                if at >= end {
                    return NONE;
                }
                while comments.get(next).is_some_and(|comment| comment.1 <= at) {
                    next += 1;
                }
                match comments.get(next) {
                    Some(comment) if comment.0 <= at => at = comment.1,
                    _ => return at,
                }
            }
        })
        .collect()
}

/// The first character on the line from `start` that is not closing punctuation: a line of
/// `});` says nothing of its own, and `} else {` belongs to what follows the brace.
fn past_closers(source: &str, start: u32, end: u32) -> Option<u32> {
    let line = source.get(start as usize..end as usize)?;
    let at = line.find(|char: char| !char.is_whitespace() && !matches!(char, '}' | ')' | ']' | ';' | ','))?;
    Some(start + to_u32(at))
}

/// [`past_closers`], also past type syntax: `} as const satisfies Shape;` and the lines of a
/// type written over several say nothing of their own either. `types` is sorted and nothing in it nests.
fn past_types(source: &str, start: u32, end: u32, types: &[(u32, u32)]) -> Option<u32> {
    let mut at = start;
    loop {
        at = past_closers(source, at, end)?;
        let before = types.partition_point(|span| span.0 <= at).checked_sub(1);
        match before.and_then(|before| types.get(before)) {
            Some(span) if at < span.1 => at = span.1,
            _ => return Some(at),
        }
    }
}

struct RawUnit {
    start: u32,
    end: u32,
    function: u32,
    slot: u32,
}

struct RawFunction {
    name: Box<str>,
    start: u32,
    slot: u32,
}

struct RawArm {
    start: u32,
    end: u32,
    hits: ArmHits,
}

struct RawBranch {
    kind: BranchKind,
    start: u32,
    arms: Vec<RawArm>,
}

/// A name, and for methods the span, that the next function takes from its parent.
struct Pending {
    name: Option<Box<str>>,
    span: Option<Span>,
}

#[derive(Default)]
struct Collector {
    /// Byte offset probed for each slot, and where what it answers for ends.
    probes: Vec<(u32, u32)>,
    units: Vec<RawUnit>,
    functions: Vec<RawFunction>,
    branches: Vec<RawBranch>,
    function_ends: Vec<u32>,
    /// Spans of type syntax, which a type stripper blanks: none of it runs.
    types: Vec<(u32, u32)>,
    pending: Option<Pending>,
    /// Start and slot of the statement being entered, for the `if` that reads its count.
    statement: (u32, u32),
    /// Where the `export` in front of the next declaration starts: its line belongs to the declaration.
    export: Option<u32>,
}

impl Collector {
    fn slot(&mut self, offset: u32, bound: u32) -> u32 {
        self.probes.push((offset, bound));
        to_u32(self.probes.len() - 1)
    }

    fn statement(&mut self, span: Span, probe: u32) {
        let slot = self.slot(probe, span.end);
        let start = self.export.take().unwrap_or(span.start);
        self.units.push(RawUnit { start, end: span.end, function: NONE, slot });
        self.statement = (span.start, slot);
    }

    fn function(&mut self, name: Option<Box<str>>, span: Span, probe: u32) {
        let slot = self.slot(probe, span.end);
        let function = to_u32(self.functions.len());
        let name = name.unwrap_or_else(|| "(anonymous)".into());
        let start = self.export.take().unwrap_or(span.start);
        self.functions.push(RawFunction { name, start, slot });
        self.units.push(RawUnit { start, end: span.end, function, slot });
        self.function_ends.push(span.end);
    }

    fn arm(&mut self, span: Span) -> RawArm {
        RawArm { start: span.start, end: span.end, hits: ArmHits::Slot(self.slot(span.start, span.end)) }
    }

    fn name_function(&mut self, name: Option<Box<str>>, value: &Expression<'_>, span: Option<Span>) {
        if matches!(value, Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_)) {
            self.pending = Some(Pending { name, span });
        }
    }

    fn build(
        mut self,
        source: &str,
        lines: LineIndex,
        first_code: Vec<u32>,
        ignored: &Ignored,
        parsed: bool,
    ) -> Syntax {
        // Units arrive sorted by start, outermost first.
        self.units.retain(|unit| !ignored.contains(unit.start));
        let mut units: Vec<Unit> = Vec::with_capacity(self.units.len());
        let mut stack: Vec<u32> = Vec::new();
        for unit in &self.units {
            while stack.last().and_then(|top| units.get(*top as usize)).is_some_and(|top| top.end <= unit.start) {
                stack.pop();
            }
            let parent = stack.last().copied().unwrap_or(NONE);
            stack.push(to_u32(units.len()));
            units.push(Unit {
                start: unit.start,
                end: unit.end,
                line: lines.line_of(unit.start),
                parent,
                function: unit.function,
                slot: unit.slot,
            });
        }

        self.types.sort_unstable();
        // Type arguments lie inside the spans of what holds them: only the outermost count.
        let mut outer = 0;
        self.types.retain(|span| {
            let kept = span.1 > outer;
            outer = outer.max(span.1);
            kept
        });
        let mut owner = Vec::with_capacity(first_code.len());
        let mut line_slot = Vec::with_capacity(first_code.len());
        for (at, code) in first_code.iter().copied().enumerate() {
            let end = lines.range(to_u32(at + 1)).map_or(code, |range| range.1);
            // A line of closing punctuation runs nothing of its own.
            let probe = (code != NONE && !ignored.contains(code))
                .then(|| past_types(source, code, end, &self.types))
                .flatten()
                .filter(|probe| *probe < end);
            let innermost = probe.and_then(|_| innermost(&units, code));
            owner.push(innermost.unwrap_or(NONE));
            line_slot.push(innermost.and(probe).map_or(NONE, |probe| self.slot(probe, end)));
        }

        // Function indexes stay stable: units point at them.
        let functions = self
            .functions
            .iter_mut()
            .map(|function| FunctionSite {
                name: std::mem::take(&mut function.name),
                line: if ignored.contains(function.start) { NONE } else { lines.line_of(function.start) },
                slot: function.slot,
            })
            .collect();
        let branches = self
            .branches
            .iter()
            .filter(|branch| !ignored.contains(branch.start))
            .filter_map(|branch| {
                let arms: Vec<Arm> = branch
                    .arms
                    .iter()
                    .filter(|arm| !ignored.contains(arm.start))
                    .map(|arm| Arm { line: lines.line_of(arm.start), hits: arm.hits })
                    .collect();
                (!arms.is_empty()).then(|| BranchSite { kind: branch.kind, line: lines.line_of(branch.start), arms })
            })
            .collect();

        let mut order: Vec<(u32, u32, u32)> =
            self.probes.iter().enumerate().map(|(slot, probe)| (probe.0, probe.1, to_u32(slot))).collect();
        order.sort_unstable();
        let offsets16 = utf16_offsets(source, order.iter().map(|probe| probe.0));
        let probes = order
            .iter()
            .zip(&offsets16)
            .map(|((offset, bound, slot), offset16)| Probe {
                offset: *offset,
                bound: *bound,
                offset16: *offset16,
                slot: *slot,
            })
            .collect();
        self.function_ends.sort_unstable();
        let function_ends = utf16_offsets(source, self.function_ends.iter().copied());

        Syntax {
            parsed,
            ignore_file: ignored.file,
            utf16_len: utf16_len(source),
            lines,
            first_code,
            owner,
            line_slot,
            units,
            functions,
            branches,
            function_ends,
            slots: self.probes.len(),
            probes,
        }
    }
}

/// The innermost unit containing byte `offset`.
fn innermost(units: &[Unit], offset: u32) -> Option<u32> {
    let mut at = to_u32(units.partition_point(|unit| unit.start <= offset)).checked_sub(1)?;
    loop {
        let unit = units.get(at as usize)?;
        if offset < unit.end {
            return Some(at);
        }
        at = unit.parent;
    }
}

fn key_name(key: &PropertyKey<'_>) -> Option<Box<str>> {
    match key {
        PropertyKey::PrivateIdentifier(name) => Some(format!("#{}", name.name).into()),
        key => key.static_name().map(|name| name.display().to_string().into()),
    }
}

fn logical_leaves<'b, 'a>(expression: &'b Expression<'a>, leaves: &mut Vec<&'b Expression<'a>>) {
    match expression {
        Expression::LogicalExpression(inner) => {
            logical_leaves(&inner.left, leaves);
            logical_leaves(&inner.right, leaves);
        }
        Expression::ParenthesizedExpression(inner) if matches!(inner.expression, Expression::LogicalExpression(_)) => {
            logical_leaves(&inner.expression, leaves);
        }
        leaf => leaves.push(leaf),
    }
}

impl<'a> Visit<'a> for Collector {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        if matches!(
            it,
            Statement::BreakStatement(_)
                | Statement::ContinueStatement(_)
                | Statement::DebuggerStatement(_)
                | Statement::DoWhileStatement(_)
                | Statement::ExpressionStatement(_)
                | Statement::ForInStatement(_)
                | Statement::ForOfStatement(_)
                | Statement::ForStatement(_)
                | Statement::IfStatement(_)
                | Statement::LabeledStatement(_)
                | Statement::ReturnStatement(_)
                | Statement::SwitchStatement(_)
                | Statement::ThrowStatement(_)
                | Statement::TryStatement(_)
                | Statement::WhileStatement(_)
                | Statement::WithStatement(_)
        ) {
            let span = it.span();
            self.statement(span, span.start);
        }
        walk::walk_statement(self, it);
    }

    fn visit_declaration(&mut self, it: &Declaration<'a>) {
        match it {
            Declaration::VariableDeclaration(declaration) if !declaration.declare => {
                self.statement(declaration.span, declaration.span.start);
            }
            Declaration::TSEnumDeclaration(declaration) if !declaration.declare && !declaration.r#const => {
                self.statement(declaration.span, declaration.span.start);
            }
            Declaration::FunctionDeclaration(_) | Declaration::ClassDeclaration(_) => {}
            Declaration::TSNamespaceDeclaration(declaration) if !declaration.declare => {}
            // Types and ambient declarations leave nothing to run.
            _ => {
                let span = it.span();
                self.types.push((span.start, span.end));
                return;
            }
        }
        walk::walk_declaration(self, it);
    }

    fn visit_module_declaration(&mut self, it: &ModuleDeclaration<'a>) {
        match it {
            ModuleDeclaration::ExportAllDeclaration(declaration) if !declaration.export_kind.is_type() => {
                self.statement(declaration.span, declaration.span.start);
            }
            ModuleDeclaration::ExportFromDeclaration(declaration) if !declaration.export_kind.is_type() => {
                if declaration.specifiers.is_empty() || declaration.specifiers.iter().any(|s| !s.export_kind.is_type())
                {
                    self.statement(declaration.span, declaration.span.start);
                    for specifier in &declaration.specifiers {
                        if specifier.export_kind.is_type() {
                            self.types.push((specifier.span.start, specifier.span.end));
                        }
                    }
                }
            }
            ModuleDeclaration::ExportDefaultDeclaration(declaration) => {
                if !matches!(
                    declaration.declaration,
                    ExportDefaultDeclarationKind::FunctionDeclaration(_)
                        | ExportDefaultDeclarationKind::ClassDeclaration(_)
                        | ExportDefaultDeclarationKind::TSInterfaceDeclaration(_)
                ) {
                    self.statement(declaration.span, declaration.span.start);
                } else if !matches!(declaration.declaration, ExportDefaultDeclarationKind::TSInterfaceDeclaration(_)) {
                    self.export = Some(declaration.span.start);
                }
            }
            ModuleDeclaration::TSExportAssignment(declaration) => {
                self.statement(declaration.span, declaration.span.start);
            }
            ModuleDeclaration::ExportDeclaration(declaration) => {
                let widens = match &declaration.declaration {
                    Declaration::VariableDeclaration(inner) => !inner.declare,
                    Declaration::FunctionDeclaration(inner) => !inner.declare && inner.body.is_some(),
                    Declaration::ClassDeclaration(inner) => !inner.declare,
                    Declaration::TSEnumDeclaration(inner) => !inner.declare && !inner.r#const,
                    _ => false,
                };
                self.export = widens.then_some(declaration.span.start);
            }
            _ => return,
        }
        walk::walk_module_declaration(self, it);
        self.export = None;
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        if !it.declare {
            // Defining a class runs its heritage and decorators; the members answer for themselves.
            if it.r#type == ClassType::ClassDeclaration {
                self.statement(Span::new(it.span.start, it.body.span.start.saturating_add(1)), it.span.start);
            }
            if let Some(first) = it.implements.first() {
                // From the name before it, so the keyword goes too.
                let before = it.heritage.as_ref().map(|heritage| heritage.span().end);
                let before = before.or_else(|| it.type_parameters.as_ref().map(|parameters| parameters.span.end));
                let before = before.or_else(|| it.id.as_ref().map(|id| id.span.end));
                self.types.push((before.unwrap_or(first.span.start), it.body.span.start));
            }
            // V8 reports an implicit constructor as a function spanning the class.
            self.function_ends.push(it.span.end);
            walk::walk_class(self, it);
        }
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        let pending = self.pending.take();
        let Some(body) = it.body.as_ref().filter(|_| !it.declare) else {
            // An overload or an ambient signature.
            self.types.push((it.span.start, it.span.end));
            return;
        };
        let (pending_name, span) = pending.map_or((None, None), |pending| (pending.name, pending.span));
        let name = it.id.as_ref().map(|id| id.name.as_str().into()).or(pending_name);
        self.function(name, span.unwrap_or(it.span), body.span.start);
        walk::walk_function(self, it, flags);
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        let name = self.pending.take().and_then(|pending| pending.name);
        match &it.body {
            ArrowFunctionBody::FunctionBody(body) => self.function(name, it.span, body.span.start),
            expression => {
                let span = expression.span();
                self.function(name, it.span, span.start);
                self.statement(span, span.start);
            }
        }
        walk::walk_arrow_function_expression(self, it);
    }

    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        for decorator in &it.decorators {
            self.visit_decorator(decorator);
        }
        self.visit_property_key(&it.key);
        self.pending = Some(Pending { name: key_name(&it.key), span: Some(it.span) });
        self.visit_function(&it.value, ScopeFlags::Function);
        self.pending = None;
    }

    fn visit_object_property(&mut self, it: &ObjectProperty<'a>) {
        self.visit_property_key(&it.key);
        self.name_function(key_name(&it.key), &it.value, None);
        self.visit_expression(&it.value);
        self.pending = None;
    }

    fn visit_object_method_property(&mut self, it: &ObjectMethodProperty<'a>) {
        self.visit_property_key(&it.key);
        let span = (it.kind == ObjectMethodKind::Method).then_some(it.span);
        self.pending = Some(Pending { name: key_name(&it.key), span });
        self.visit_function(&it.value, ScopeFlags::Function);
        self.pending = None;
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let (BindingPattern::BindingIdentifier(id), Some(init)) = (&it.id, &it.init) {
            self.name_function(Some(id.name.as_str().into()), init, None);
        }
        walk::walk_variable_declarator(self, it);
        self.pending = None;
    }

    fn visit_property_definition(&mut self, it: &PropertyDefinition<'a>) {
        if it.declare {
            return;
        }
        // V8 reports field initialisers as one function per class, from the first field's key to the
        // end of the last field: its value, or its key when it has none.
        if let Some(value) = &it.value {
            // Only the value lies inside that function.
            let span = value.span();
            self.statement(it.span, span.start);
            self.function_ends.push(span.end);
            self.name_function(key_name(&it.key), value, None);
        } else {
            let bare = matches!(
                it.key,
                PropertyKey::StaticIdentifier(_)
                    | PropertyKey::PrivateIdentifier(_)
                    | PropertyKey::StringLiteral(_)
                    | PropertyKey::NumericLiteral(_)
                    | PropertyKey::BigIntLiteral(_)
            );
            // A computed key ends at its bracket.
            self.function_ends.push(it.key.span().end.saturating_add(u32::from(!bare)));
        }
        walk::walk_property_definition(self, it);
        self.pending = None;
    }

    fn visit_ts_type_annotation(&mut self, it: &TSTypeAnnotation<'a>) {
        self.types.push((it.span.start, it.span.end));
    }

    fn visit_ts_type_parameter_declaration(&mut self, it: &TSTypeParameterDeclaration<'a>) {
        self.types.push((it.span.start, it.span.end));
    }

    fn visit_ts_type_parameter_instantiation(&mut self, it: &TSTypeParameterInstantiation<'a>) {
        self.types.push((it.span.start, it.span.end));
    }

    fn visit_ts_as_expression(&mut self, it: &TSAsExpression<'a>) {
        self.types.push((it.expression.span().end, it.span.end));
        self.visit_expression(&it.expression);
    }

    fn visit_ts_satisfies_expression(&mut self, it: &TSSatisfiesExpression<'a>) {
        self.types.push((it.expression.span().end, it.span.end));
        self.visit_expression(&it.expression);
    }

    fn visit_ts_type_assertion(&mut self, it: &TSTypeAssertion<'a>) {
        self.types.push((it.span.start, it.expression.span().start));
        self.visit_expression(&it.expression);
    }

    fn visit_static_block(&mut self, it: &StaticBlock<'a>) {
        // The `static {` line runs when its first statement does; an empty block runs nothing.
        if let Some(first) = it.body.first() {
            self.statement(it.span, first.span().start);
        }
        walk::walk_static_block(self, it);
    }

    fn visit_if_statement(&mut self, it: &IfStatement<'a>) {
        let whole = (self.statement.0 == it.span.start).then_some(self.statement.1);
        let consequent = self.arm(it.consequent.span());
        let taken = match consequent.hits {
            ArmHits::Slot(slot) => slot,
            ArmHits::Rest { taken, .. } => taken,
        };
        let mut arms = vec![consequent];
        match (&it.alternate, whole) {
            (Some(alternate), _) => arms.push(self.arm(alternate.span())),
            (None, Some(whole)) => {
                arms.push(RawArm { start: it.span.start, end: it.span.start, hits: ArmHits::Rest { whole, taken } });
            }
            (None, None) => {}
        }
        self.branches.push(RawBranch { kind: BranchKind::If, start: it.span.start, arms });
        walk::walk_if_statement(self, it);
    }

    fn visit_conditional_expression(&mut self, it: &ConditionalExpression<'a>) {
        let arms = vec![self.arm(it.consequent.span()), self.arm(it.alternate.span())];
        self.branches.push(RawBranch { kind: BranchKind::Conditional, start: it.span.start, arms });
        walk::walk_conditional_expression(self, it);
    }

    fn visit_logical_expression(&mut self, it: &LogicalExpression<'a>) {
        // `a && b || c` is one branch with three arms, as Istanbul counts it.
        let mut leaves = Vec::new();
        logical_leaves(&it.left, &mut leaves);
        logical_leaves(&it.right, &mut leaves);
        let arms = leaves.iter().map(|leaf| self.arm(leaf.span())).collect();
        self.branches.push(RawBranch { kind: BranchKind::Logical, start: it.span.start, arms });
        for leaf in leaves {
            self.visit_expression(leaf);
        }
    }

    fn visit_switch_statement(&mut self, it: &SwitchStatement<'a>) {
        let arms = it.cases.iter().map(|case| self.arm(case.span)).collect();
        self.branches.push(RawBranch { kind: BranchKind::Switch, start: it.span.start, arms });
        walk::walk_switch_statement(self, it);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{BranchKind, Syntax};

    fn syntax(source: &str) -> Syntax {
        Syntax::new(Path::new("a.ts"), source)
    }

    fn executable(syntax: &Syntax) -> Vec<u32> {
        (1..=syntax.lines.count()).filter(|line| syntax.executable(*line)).collect()
    }

    #[test]
    fn types_comments_and_blank_lines_do_not_run() {
        let syntax = syntax(
            "import { a } from './a'\n\
             interface Foo {\n  a: number\n}\n\
             // comment\n\
             \n\
             declare const x: number\n\
             type T = string\n\
             export const value = call(\n  1,\n)\n\
             /* block\n   comment */\n\
             function overload(a: string): void\n\
             function overload(a: unknown) {\n  return a\n}\n",
        );
        assert!(syntax.parsed);
        assert_eq!(executable(&syntax), [9, 10, 15, 16]);
        assert_eq!(
            syntax.functions.iter().map(|function| (&*function.name, function.line)).collect::<Vec<_>>(),
            [("overload", 15)]
        );
    }

    #[test]
    fn type_syntax_does_not_run() {
        let syntax = syntax(
            "export function build<\n  T,\n>(\n  input: T,\n): Map<\n  string,\n  T\n> {\n\
             \x20 interface Local {\n    a: number\n  }\n\
             \x20 const shape = {\n    a: 1,\n  } as const satisfies Record<\n    string,\n    number\n  >;\n\
             \x20 const cast = input as\n    unknown as Local;\n\
             \x20 return new Map<\n    string,\n    T\n  >([[String(shape.a + cast.a), input]]);\n}\n\
             class Box<T>\n  extends Base<T>\n  implements Iterable<T>,\n    Named\n{\n  private value: T;\n}\n",
        );
        assert!(syntax.parsed);
        assert_eq!(executable(&syntax), [1, 3, 4, 8, 12, 13, 18, 20, 23, 25, 26, 29]);
    }

    #[test]
    fn fields_without_a_value_end_the_initialiser_v8_reports() {
        let source = "class A {\n  a = 1;\n  private value: string;\n}\nclass B { [k]; }\nclass C { static s; }\n";
        let syntax = syntax(source);
        let end = |text: &str| u32::try_from(source.find(text).expect("in source") + text.len()).expect("small");
        for text in ["private value", "[k]", "static s"] {
            assert!(syntax.function_ends.binary_search(&end(text)).is_ok(), "{text}");
        }
    }

    #[test]
    fn functions_take_names_from_where_they_are_bound() {
        let syntax = syntax(
            "const arrow = () => 1\n\
             class K {\n  method() {}\n  #secret = () => 2\n  static field = 3\n}\n\
             const object = { key: function () {}, short() {} }\n\
             export default function () {}\n",
        );
        let names: Vec<&str> = syntax.functions.iter().map(|function| &*function.name).collect();
        assert_eq!(names, ["arrow", "method", "#secret", "key", "short", "(anonymous)"]);
    }

    #[test]
    fn branches_have_one_arm_per_path() {
        let syntax = syntax(
            "if (a) { b() }\n\
             if (a) { b() } else if (c) { d() } else { e() }\n\
             const x = a ? b : c\n\
             const y = a && (b || c) && d\n\
             switch (a) { case 1: break; default: }\n",
        );
        let shape: Vec<(BranchKind, u32, usize)> =
            syntax.branches.iter().map(|branch| (branch.kind, branch.line, branch.arms.len())).collect();
        assert_eq!(
            shape,
            [
                (BranchKind::If, 1, 2),
                (BranchKind::If, 2, 2),
                (BranchKind::If, 2, 2),
                (BranchKind::Conditional, 3, 2),
                (BranchKind::Logical, 4, 4),
                (BranchKind::Switch, 5, 2),
            ]
        );
    }

    #[test]
    fn ignore_comments_remove_what_they_name() {
        let syntax = syntax(
            "/* istanbul ignore next */\n\
             function skipped() {\n  return 1\n}\n\
             const kept = 1\n\
             /* c8 ignore start */\n\
             const hidden = 2\n\
             /* c8 ignore stop */\n\
             // v8 ignore next 2\n\
             const one = 1\n\
             const two = 2\n\
             const three = 3\n\
             /* istanbul ignore else */\n\
             if (kept) {\n  one\n} else {\n  two\n}\n",
        );
        assert_eq!(executable(&syntax), [5, 12, 14, 15, 16]);
        assert!(!syntax.ignore_file);
        assert!(super::Syntax::new(Path::new("a.js"), "/* istanbul ignore file */\nrun()\n").ignore_file);
    }

    #[test]
    fn anything_else_is_kept_as_lines_only() {
        let syntax = Syntax::new(Path::new("a.vue"), "<template>\n\n</template>\n");
        assert!(!syntax.parsed);
        assert_eq!((syntax.has_code(1), syntax.has_code(2)), (true, false));
        assert!(executable(&syntax).is_empty());
    }

    #[test]
    fn object_members_name_functions_and_start_them_where_they_did() {
        let source = "const o = {\n  plain: function () {},\n  m() {},\n  async am() {},\n  *gen() {},\n  get g() { return 1 },\n  set s(v) {},\n  [k]() {},\n  'str'() {},\n  nested: { inner() {} },\n}\n";
        let syntax = syntax(source);
        let starts: Vec<(&str, &str)> = syntax
            .units
            .iter()
            .filter(|unit| unit.function != crate::text::NONE)
            .map(|unit| {
                let name = &*syntax.functions[unit.function as usize].name;
                let text = source.get(unit.start as usize..).unwrap_or_default();
                (name, text.split(['\n', '{']).next().unwrap_or_default())
            })
            .collect();
        assert_eq!(
            starts,
            [
                ("plain", "function () "),
                ("m", "m() "),
                ("am", "async am() "),
                ("gen", "*gen() "),
                ("g", "() "),
                ("s", "(v) "),
                ("(anonymous)", "[k]() "),
                ("str", "'str'() "),
                ("inner", "inner() "),
            ]
        );
    }
}
