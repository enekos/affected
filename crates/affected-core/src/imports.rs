use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, BinaryOperator, CallExpression, Expression, ImportExpression, NewExpression, ObjectPropertyKind,
    TSImportEqualsDeclaration, TSImportType, TSModuleReference, TemplateLiteral, VariableDeclarator,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{GetSpan, SourceType};

/// How a request names its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A module specifier, resolved like `import` resolves it.
    Module,
    Bound(crate::bindings::Binding),
    Require,
    DynamicImport,
    Unknown,
    /// A path relative to the importing file's directory: a `/// <reference path>`, an asset
    /// read through `join(__dirname, …)` or `new URL(…, import.meta.url)`. A directory stands
    /// for everything below it.
    File,
    /// A glob relative to the importing file's directory: `import.meta.glob`, `require.context`.
    /// A leading `/` makes it relative to the project instead, as Vite reads it.
    Glob,
    GlobExcept(Vec<String>),
    /// A computed request, `` import(`./pages/${p}.ts`) `` or `'./pages/' + p`, as a glob whose
    /// `*` also crosses directories, since the value may hold a `/`: a webpack context.
    Context,
    /// The `@jsxImportSource` pragma: the package the JSX of this file compiles against.
    JsxImportSource,
}

/// One module request found in a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Specifier {
    pub(crate) request: Box<str>,
    pub(crate) type_only: bool,
    pub(crate) kind: Kind,
}

/// Single-file components whose `<script>` blocks are parsed as TypeScript.
const COMPONENT_EXTENSIONS: [&str; 3] = ["vue", "svelte", "astro"];

/// Test-runner calls whose first argument names a module.
const MOCK_OBJECTS: [&str; 2] = ["jest", "vi"];
const MOCK_METHODS: [&str; 8] =
    ["mock", "doMock", "unmock", "requireActual", "requireMock", "importActual", "importMock", "createMockFromModule"];

fn is_component(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| COMPONENT_EXTENSIONS.contains(&extension))
}

/// Whether a path is parsed for imports or kept as a leaf of the graph.
pub(crate) fn is_parseable(path: &Path) -> bool {
    SourceType::from_path(path).is_ok() || is_component(path)
}

/// A declaration file alone cannot show which packages the implementation imports.
pub(crate) fn is_implementation(path: &Path) -> bool {
    is_component(path) || SourceType::from_path(path).is_ok_and(|kind| !kind.is_typescript_definition())
}

/// Every module request in `source`: static imports and re-exports, `import()`,
/// `require()`, `import x = require()`, `import('…')` types, triple-slash references,
/// test-runner mocks, globs and asset paths.
pub(crate) fn extract(path: &Path, source: &str, bindings: bool) -> Vec<Specifier> {
    if is_component(path) {
        let mut found = Vec::new();
        for (script, source_type, src) in component_scripts(source) {
            if let Some(src) = src {
                found.push(Specifier { request: src.into(), type_only: false, kind: Kind::Module });
            }
            found.extend(extract_script(script, source_type, false));
        }
        return found;
    }
    match SourceType::from_path(path) {
        Ok(source_type) => extract_script(source, source_type, bindings),
        Err(_) => Vec::new(),
    }
}

/// The `<script>` blocks of a component, and an Astro component's `---` frontmatter, each with
/// the `src` it loads its code from, if any.
fn component_scripts(source: &str) -> impl Iterator<Item = (&str, SourceType, Option<&str>)> {
    let typescript = SourceType::ts();
    let frontmatter = source
        .strip_prefix("---")
        .and_then(|rest| rest.find("\n---").and_then(|end| rest.get(..end)))
        .map(|block| (block, typescript, None));
    let mut rest = source;
    let blocks = std::iter::from_fn(move || {
        loop {
            let open = rest.find("<script")?;
            let after_tag = rest.get(open + "<script".len()..)?;
            // `<scripts>` or `<script-x>` is another element.
            if !after_tag.starts_with(|c: char| c == '>' || c == '/' || c.is_ascii_whitespace()) {
                rest = after_tag;
                continue;
            }
            let tag_end = tag_end(after_tag)?;
            let tag = after_tag.get(..tag_end)?;
            let body = after_tag.get(tag_end + 1..)?;
            let (body, next) = if tag.ends_with('/') {
                ("", body)
            } else {
                let body_end = body.find("</script>")?;
                (body.get(..body_end)?, body.get(body_end..)?)
            };
            rest = next;
            let source_type = match attribute(tag, "lang") {
                Some("js") => SourceType::mjs(),
                Some("jsx") => SourceType::jsx(),
                Some("tsx") => SourceType::tsx(),
                _ => typescript,
            };
            return Some((body, source_type, attribute(tag, "src")));
        }
    });
    frontmatter.into_iter().chain(blocks)
}

/// Where the attributes of a tag end: the first `>` outside a quoted value, so
/// `generic="T extends Record<string, number>"` stays inside the tag.
fn tag_end(tag: &str) -> Option<usize> {
    let mut quote = None;
    for (index, character) in tag.char_indices() {
        match (quote, character) {
            (None, '"' | '\'') => quote = Some(character),
            (Some(open), _) if open == character => quote = None,
            (None, '>') => return Some(index),
            _ => {}
        }
    }
    None
}

/// The value of attribute `name` in the attribute text of a tag; `None` without a value.
fn attribute<'t>(tag: &'t str, name: &str) -> Option<&'t str> {
    let mut rest = tag;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if rest.is_empty() {
            return None;
        }
        let name_end = rest.find(|c: char| c.is_ascii_whitespace() || c == '=' || c == '/').unwrap_or(rest.len());
        let (key, after) = rest.split_at(name_end);
        let after = after.trim_start();
        let Some(value) = after.strip_prefix('=') else {
            rest = after;
            continue;
        };
        let value = value.trim_start();
        let (found, next) = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => {
                let inner = value.get(1..)?;
                let end = inner.find(quote)?;
                (inner.get(..end)?, inner.get(end + 1..)?)
            }
            _ => {
                let end = value.find(|c: char| c.is_ascii_whitespace()).unwrap_or(value.len());
                value.split_at(end)
            }
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(found);
        }
        rest = next;
    }
}

fn extract_script(source: &str, source_type: SourceType, bindings: bool) -> Vec<Specifier> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type)
        .with_options(ParseOptions { parse_regular_expression: false, ..ParseOptions::default() })
        .parse();

    let mut found = Vec::with_capacity(parsed.module_record.requested_modules.len());
    let mut bindings = if bindings && parsed.diagnostics.is_empty() {
        crate::bindings::requests(&parsed.program)
    } else {
        Default::default()
    };
    for (request, occurrences) in &parsed.module_record.requested_modules {
        found.push(Specifier {
            request: request.as_str().into(),
            type_only: occurrences.iter().all(|occurrence| occurrence.is_type),
            kind: bindings.remove(request.as_str()).map(Kind::Bound).unwrap_or(Kind::Module),
        });
    }

    for comment in &parsed.program.comments {
        let span = comment.content_span();
        let Some(text) = source.get(span.start as usize..span.end as usize) else { continue };
        if let Some(specifier) = comment.is_line().then(|| triple_slash(text)).flatten() {
            found.push(specifier);
        }
        if let Some(package) = jsx_import_source(text) {
            found.push(Specifier { request: package.into(), type_only: false, kind: Kind::JsxImportSource });
        }
    }

    if !parsed.diagnostics.is_empty() {
        found.push(Specifier { request: "syntax error".into(), type_only: false, kind: Kind::Unknown });
    }
    let mut visitor = Collector { found: &mut found, source, requires: Vec::new() };
    visitor.visit_program(&parsed.program);
    found
}

/// `/// <reference path="…" />` and `/// <reference types="…" />`; `text` follows the `//`.
fn triple_slash(text: &str) -> Option<Specifier> {
    let reference = text.strip_prefix('/')?.trim_start().strip_prefix("<reference")?;
    let attribute = |name: &str| {
        let value = reference.split_once(&format!("{name}="))?.1;
        let quote = value.chars().next().filter(|quote| *quote == '"' || *quote == '\'')?;
        value.get(1..)?.split(quote).next()
    };
    let (request, kind) = match (attribute("path"), attribute("types")) {
        (Some(path), _) => (path, Kind::File),
        (None, Some(types)) => (types, Kind::Module),
        (None, None) => return None,
    };
    Some(Specifier { request: request.into(), type_only: true, kind })
}

/// `@jsxImportSource preact` in a comment.
fn jsx_import_source(comment: &str) -> Option<&str> {
    let (_, rest) = comment.split_once("@jsxImportSource")?;
    rest.split_whitespace().next().filter(|package| !package.starts_with('*'))
}

struct Collector<'s> {
    found: &'s mut Vec<Specifier>,
    source: &'s str,
    /// Names bound to `createRequire(…)`, `require` or another such name, which load modules as `require` does.
    requires: Vec<String>,
}

/// The text of a string literal, or of a template literal without substitutions.
/// `None` also covers literals with lone surrogates, which no file path can match.
fn literal<'e>(expression: &'e Expression<'_>) -> Option<&'e str> {
    match expression.get_inner_expression() {
        Expression::StringLiteral(literal) => literal.value.as_str(),
        Expression::TemplateLiteral(template) => template.single_quasi().and_then(|text| text.as_str()),
        _ => None,
    }
}

fn argument_literal<'e>(argument: Option<&'e Argument<'_>>) -> Option<&'e str> {
    literal(argument?.as_expression()?)
}

/// A dynamic path as a [`Kind::Context`] glob: `` `./locales/${l}.json` `` → `./locales/*.json`,
/// `'./pages/' + name` → `./pages/*`. Only relative paths with a static directory qualify,
/// since anything else could name any module.
fn dynamic_glob(expression: &Expression<'_>) -> Option<String> {
    let pattern = match expression.get_inner_expression() {
        Expression::TemplateLiteral(template) => template_glob(template)?,
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            let mut pattern = literal(&binary.left).map(str::to_owned).or_else(|| dynamic_glob(&binary.left))?;
            pattern.push('*');
            if let Some(suffix) = literal(&binary.right) {
                pattern.push_str(suffix);
            }
            pattern
        }
        _ => return None,
    };
    let relative = pattern.starts_with("./") || pattern.starts_with("../");
    let static_dir = pattern.split('*').next().is_some_and(|prefix| prefix.trim_start_matches("./").contains('/'));
    (relative && static_dir).then(|| collapse_stars(&pattern))
}

fn template_glob(template: &TemplateLiteral<'_>) -> Option<String> {
    let mut pattern = String::new();
    for (index, quasi) in template.quasis.iter().enumerate() {
        if index > 0 {
            pattern.push('*');
        }
        pattern.push_str(quasi.value.cooked?.as_str()?);
    }
    Some(pattern)
}

/// `**` stays a recursive wildcard; runs of single stars from adjacent substitutions fold.
fn collapse_stars(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut stars = 0;
    for character in pattern.chars().chain(std::iter::once('\0')) {
        if character == '*' {
            stars += 1;
            continue;
        }
        out.push_str(match stars {
            0 => "",
            1 => "*",
            _ => "**",
        });
        stars = 0;
        if character != '\0' {
            out.push(character);
        }
    }
    out
}

fn is_dirname(expression: &Expression<'_>) -> bool {
    expression.is_specific_id("__dirname") || is_import_meta(expression, "dirname")
}

fn is_import_meta(expression: &Expression<'_>, property: &str) -> bool {
    match expression.get_inner_expression() {
        Expression::StaticMemberExpression(member) => {
            matches!(member.object.get_inner_expression(), Expression::ImportMeta(_))
                && member.property.name == property
        }
        _ => false,
    }
}

/// `createRequire(…)` or `module.createRequire(…)`.
fn is_create_require(expression: &Expression<'_>) -> bool {
    let Expression::CallExpression(call) = expression.get_inner_expression() else { return false };
    match call.callee.get_inner_expression() {
        Expression::StaticMemberExpression(member) => member.property.name == "createRequire",
        callee => callee.is_specific_id("createRequire"),
    }
}

/// The string value of property `name` of an object literal.
fn property<'e>(expression: Option<&'e Expression<'_>>, name: &str) -> Option<Option<&'e str>> {
    let Expression::ObjectExpression(object) = expression?.get_inner_expression() else { return None };
    object.properties.iter().find_map(|property| match property {
        ObjectPropertyKind::ObjectProperty(property) if property.key.is_specific_static_name(name) => {
            Some(literal(&property.value))
        }
        _ => None,
    })
}

impl Collector<'_> {
    fn push(&mut self, request: impl Into<Box<str>>, kind: Kind) {
        self.found.push(Specifier { request: request.into(), type_only: false, kind });
    }

    fn unknown(&mut self, expression: &impl GetSpan) {
        self.push(expression.span().source_text(self.source), Kind::Unknown);
    }

    fn push_module(&mut self, request: Option<&str>) {
        if let Some(request) = request {
            self.push(request, Kind::Module);
        }
    }

    /// `join(__dirname, 'a', 'b')` / `path.resolve(import.meta.dirname, 'a')` with literal segments.
    fn asset_path(&mut self, call: &CallExpression<'_>) {
        let callee = call.callee.get_inner_expression();
        let is_path_call = ["join", "resolve"]
            .iter()
            .any(|name| callee.is_specific_id(*name) || callee.is_specific_member_access("path", name));
        let Some((first, rest)) = call.arguments.split_first() else { return };
        let Some(origin) = first.as_expression() else { return };
        // fileURLToPath(import.meta.url) starts at the file itself, so the first ".." names its directory.
        let file_url = matches!(origin, Expression::CallExpression(call)
            if (call.callee.is_specific_id("fileURLToPath") || call.callee.is_specific_member_access("url", "fileURLToPath"))
            && call.arguments.first().and_then(Argument::as_expression).is_some_and(|arg| is_import_meta(arg, "url")));
        if !is_path_call || rest.is_empty() || !(is_dirname(origin) || file_url) {
            return;
        }
        let segments: Option<Vec<&str>> = rest.iter().map(|argument| argument_literal(Some(argument))).collect();
        if let Some(segments) = segments {
            let mut segments = segments.into_iter();
            if file_url && segments.next() != Some("..") {
                return;
            }
            let mut request = String::from(".");
            for segment in segments {
                request.push('/');
                request.push_str(segment.trim_start_matches("./"));
            }
            self.push(request, Kind::File);
        }
    }

    /// `require(…)` and the functions that work like it: a literal is a request, a computed
    /// path a context, anything else unknown.
    fn require(&mut self, call: &CallExpression<'_>) {
        let argument = call.arguments.first().and_then(Argument::as_expression);
        if let Some(pattern) = argument.and_then(dynamic_glob) {
            self.push(pattern, Kind::Context);
        } else if let Some(request) = argument_literal(call.arguments.first()) {
            self.push(request, Kind::Require);
        } else {
            self.unknown(call);
        }
    }

    /// `import.meta.glob('./a/*.ts')`, `import.meta.glob(['./a/*', '!./a/skip.ts'], { base: './x' })`.
    /// Each call owns its exclusions so another glob or direct import can still include the same file.
    /// An alias such as `@/pages/*` is mapped through tsconfig `paths` when resolved; a computed
    /// pattern is unknown.
    fn import_meta_glob(&mut self, call: &CallExpression<'_>) {
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return self.unknown(call);
        };
        let patterns: Vec<Option<&str>> = match argument.get_inner_expression() {
            Expression::ArrayExpression(array) => {
                array.elements.iter().map(|element| element.as_expression().and_then(literal)).collect()
            }
            other => vec![literal(other)],
        };
        let base = match property(call.arguments.get(1).and_then(Argument::as_expression), "base") {
            Some(Some(base)) => Some(base.trim_end_matches('/')),
            Some(None) => return self.unknown(call),
            None => None,
        };
        // Vite joins `base` to the relative patterns only.
        let based = |pattern: &str| match base {
            Some(base) if pattern.starts_with('.') => format!("{base}/{pattern}"),
            _ => pattern.to_owned(),
        };
        let mut excluded = Vec::new();
        let mut included = Vec::new();
        for pattern in patterns {
            match pattern {
                Some(pattern) => match pattern.strip_prefix('!') {
                    Some(negated) => excluded.push(based(negated)),
                    None => included.push(based(pattern)),
                },
                None => return self.unknown(call),
            }
        }
        for pattern in included {
            self.push(pattern, if excluded.is_empty() { Kind::Glob } else { Kind::GlobExcept(excluded.clone()) });
        }
    }

    /// `new URL(path, import.meta.url)`: a path relative to the module unless it has a scheme
    /// (`https:`) or is absolute, which this module cannot locate.
    fn module_url(&mut self, it: &NewExpression<'_>) {
        let Some(argument) = it.arguments.first().and_then(Argument::as_expression) else { return };
        if let Some(pattern) = dynamic_glob(argument) {
            return self.push(pattern, Kind::Context);
        }
        match literal(argument) {
            Some(url) if url.starts_with('.') => self.push(url, Kind::File),
            Some(url) if url.starts_with('/') || url.starts_with('#') || url.starts_with('?') => self.unknown(it),
            // `lib/c.ts` is `./lib/c.ts`; a scheme comes before any `/`.
            Some(url) if !url.split('/').next().is_some_and(|first| first.contains(':')) => {
                self.push(format!("./{url}"), Kind::File);
            }
            Some(_) => {}
            None => self.unknown(it),
        }
    }

    /// An initializer whose value loads modules as `require` does: `createRequire(…)`, `require`
    /// or a name already bound to one of them. Destructuring is not an alias.
    fn loads_modules(&self, init: &Expression<'_>) -> bool {
        let init = init.get_inner_expression();
        is_create_require(init)
            || init.is_specific_id("require")
            || self.requires.iter().any(|name| init.is_specific_id(name.as_str()))
    }

    /// `require.context('./dir', recursive = true, filter)`; the filter is ignored, which can only widen the match.
    fn require_context(&mut self, call: &CallExpression<'_>) {
        let Some(dir) = argument_literal(call.arguments.first()) else { return self.unknown(call) };
        let recursive = !matches!(
            call.arguments.get(1).and_then(Argument::as_expression).map(Expression::get_inner_expression),
            Some(Expression::BooleanLiteral(flag)) if !flag.value
        );
        let dir = dir.trim_end_matches('/');
        self.push(format!("{dir}/{}", if recursive { "**/*" } else { "*" }), Kind::Glob);
    }
}

impl<'a> Visit<'a> for Collector<'_> {
    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if it.init.as_ref().is_some_and(|init| self.loads_modules(init))
            && let Some(binding) = it.id.get_binding_identifier()
        {
            self.requires.push(binding.name.as_str().to_owned());
        }
        walk::walk_variable_declarator(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let callee = it.callee.get_inner_expression();
        let aliased = self.requires.iter().any(|name| callee.is_specific_id(name.as_str()));
        if let Some(literal) = it.common_js_require() {
            if let Some(request) = literal.value.as_str() {
                self.push(request, Kind::Require);
            }
        } else if callee.is_specific_id("require")
            || callee.is_specific_member_access("module", "require")
            || aliased
            || is_create_require(callee)
        {
            self.require(it);
        } else if callee.is_specific_member_access("require", "resolve")
            || self.requires.iter().any(|name| callee.is_specific_member_access(name, "resolve"))
        {
            if let Some(request) = argument_literal(it.arguments.first()) {
                self.push(request, Kind::Require);
            } else {
                self.unknown(it);
            }
        } else if is_import_meta(callee, "resolve") {
            let argument = it.arguments.first().and_then(Argument::as_expression);
            if let Some(request) = argument.and_then(literal) {
                self.push(request, Kind::DynamicImport);
            } else if let Some(pattern) = argument.and_then(dynamic_glob) {
                self.push(pattern, Kind::Context);
            } else {
                self.unknown(it);
            }
        } else if callee.is_specific_member_access("require", "context") {
            self.require_context(it);
        } else if is_import_meta(callee, "glob") {
            self.import_meta_glob(it);
        } else if MOCK_OBJECTS
            .iter()
            .any(|object| MOCK_METHODS.iter().any(|method| callee.is_specific_member_access(object, method)))
        {
            self.push_module(argument_literal(it.arguments.first()));
        } else {
            self.asset_path(it);
        }
        walk::walk_call_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        let base_is_module_url =
            it.arguments.get(1).and_then(Argument::as_expression).is_some_and(|base| is_import_meta(base, "url"));
        if it.callee.is_specific_id("URL") && base_is_module_url {
            self.module_url(it);
        }
        walk::walk_new_expression(self, it);
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        if let Some(request) = literal(&it.source) {
            self.push(request, Kind::DynamicImport);
        } else if let Some(pattern) = dynamic_glob(&it.source) {
            self.push(pattern, Kind::Context);
        } else {
            self.unknown(it);
        }
        walk::walk_import_expression(self, it);
    }

    fn visit_ts_import_equals_declaration(&mut self, it: &TSImportEqualsDeclaration<'a>) {
        if let TSModuleReference::ExternalModuleReference(reference) = &it.module_reference
            && let Some(request) = reference.expression.value.as_str()
        {
            self.found.push(Specifier {
                request: request.into(),
                type_only: it.import_kind.is_type(),
                kind: Kind::Require,
            });
        }
        walk::walk_ts_import_equals_declaration(self, it);
    }

    fn visit_ts_import_type(&mut self, it: &TSImportType<'a>) {
        if let Some(request) = it.source.value.as_str() {
            self.found.push(Specifier { request: request.into(), type_only: true, kind: Kind::Module });
        }
        walk::walk_ts_import_type(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests(path: &str, source: &str) -> Vec<(String, bool)> {
        let mut found: Vec<_> = extract(Path::new(path), source, false)
            .into_iter()
            .filter(|s| matches!(s.kind, Kind::Module | Kind::Bound(_) | Kind::Require | Kind::DynamicImport))
            .map(|s| (s.request.into_string(), s.type_only))
            .collect();
        found.sort();
        found
    }

    fn of_kind(path: &str, source: &str, kind: Kind) -> Vec<String> {
        let mut found: Vec<_> = extract(Path::new(path), source, false)
            .into_iter()
            .filter(|s| s.kind == kind || (kind == Kind::Glob && matches!(s.kind, Kind::GlobExcept(_))))
            .map(|s| s.request.into_string())
            .collect();
        found.sort();
        found
    }

    #[test]
    fn collects_every_module_request_form() {
        let source = r#"
            import a from './a'
            import type { B } from './b'
            import { type C } from './c'
            export * from './d'
            export { e } from './e'
            export type { F } from './f'
            const g = await import('./g')
            const h = import(`./h`)
            const i = require('./i')
            import j = require('./j')
            type K = import('./k').K
            const dynamic = import(name)
        "#;
        assert_eq!(
            requests("x.ts", source),
            [
                ("./a", false),
                ("./b", true),
                ("./c", false),
                ("./d", false),
                ("./e", false),
                ("./f", true),
                ("./g", false),
                ("./h", false),
                ("./i", false),
                ("./j", false),
                ("./k", true),
            ]
            .map(|(request, type_only)| (request.to_owned(), type_only))
        );
    }

    #[test]
    fn a_value_import_wins_over_a_type_import_of_the_same_module() {
        assert_eq!(
            requests("x.ts", "import type { A } from './a'\nimport { b } from './a'"),
            [("./a".to_owned(), false)]
        );
    }

    #[test]
    fn parses_jsx_and_skips_unknown_extensions() {
        assert_eq!(
            requests("x.tsx", "import a from './a'\nexport const X = () => <div />"),
            [("./a".to_owned(), false)]
        );
        assert!(requests("x.json", "{}").is_empty());
        assert!(!is_parseable(Path::new("styles.css")));
    }

    #[test]
    fn survives_syntax_errors() {
        assert_eq!(requests("x.ts", "import a from './a'\nconst = ;"), [("./a".to_owned(), false)]);
    }

    #[test]
    fn test_runner_mocks_and_require_resolve_name_modules() {
        let source =
            "jest.mock('./a')\nvi.mock('./b', () => ({}))\nconst c = jest.requireActual('./c')\nrequire.resolve('./d')";
        let names: Vec<String> = requests("x.test.ts", source).into_iter().map(|(request, _)| request).collect();
        assert_eq!(names, ["./a", "./b", "./c", "./d"]);
    }

    #[test]
    fn triple_slash_references() {
        let source =
            "/// <reference path=\"./globals.d.ts\" />\n/// <reference types='node' />\n// <reference path=\"no\" />";
        assert_eq!(of_kind("x.ts", source, Kind::File), ["./globals.d.ts"]);
        assert_eq!(requests("x.ts", source), [("node".to_owned(), true)]);
    }

    #[test]
    fn dynamic_paths_become_globs() {
        let source = r#"
            import(`./locales/${lang}.json`)
            import('./pages/' + name)
            require(`../a/${x}/${y}.ts`)
            import.meta.glob(['./routes/**/*.tsx', '!./routes/skip.tsx'])
            import.meta.glob('./one/*.ts', { eager: true })
            require.context('./icons', false, /\.svg$/)
            require.context('./deep')
            import(`${anything}`)
            import(`./${x}`)
        "#;
        assert_eq!(
            of_kind("x.ts", source, Kind::Glob),
            ["./deep/**/*", "./icons/*", "./one/*.ts", "./routes/**/*.tsx"]
        );
        assert_eq!(of_kind("x.ts", source, Kind::Context), ["../a/*/*.ts", "./locales/*.json", "./pages/*"]);
        assert_eq!(of_kind("x.ts", source, Kind::Unknown).len(), 2);
    }

    #[test]
    fn import_meta_glob_bases_roots_and_aliases() {
        let source = r#"
            import.meta.glob('./*.ts', { base: './pages' })
            import.meta.glob(['./a/*.ts', '!./a/skip.ts'], { base: '../lib/' })
            import.meta.glob('/src/routes/*.ts')
            import.meta.glob('@/x/*')
            import.meta.glob(pattern)
            import.meta.glob('./b/*', { base })
            import.meta.glob(['./c/*', other])
        "#;
        assert_eq!(
            of_kind("x.ts", source, Kind::Glob),
            ["../lib/./a/*.ts", "./pages/./*.ts", "/src/routes/*.ts", "@/x/*"]
        );
        let excluded: Vec<_> = extract(Path::new("x.ts"), source, false)
            .into_iter()
            .filter_map(|s| match s.kind {
                Kind::GlobExcept(excluded) => Some(excluded),
                _ => None,
            })
            .collect();
        assert_eq!(excluded, [["../lib/./a/skip.ts"]]);
        assert_eq!(of_kind("x.ts", source, Kind::Unknown).len(), 3);
    }

    #[test]
    fn module_relative_requests_are_followed_or_unknown() {
        let source = r#"
            import { createRequire } from 'node:module'
            const req = createRequire(import.meta.url)
            req('./a')
            req.resolve('./b')
            req(name)
            createRequire(import.meta.url)('./c')
            module.require('./d')
            import.meta.resolve('./e.ts')
            import.meta.resolve(`./f/${x}.ts`)
            import.meta.resolve(name)
            new URL('lib/g.ts', import.meta.url)
            new URL(`./w/${n}.ts`, import.meta.url)
            new URL('/root.ts', import.meta.url)
            new URL(name, import.meta.url)
            new URL('data:text/plain,x', import.meta.url)
        "#;
        let names: Vec<String> = requests("x.ts", source).into_iter().map(|(request, _)| request).collect();
        assert_eq!(names, ["./a", "./b", "./c", "./d", "./e.ts", "node:module"]);
        assert_eq!(of_kind("x.ts", source, Kind::File), ["./lib/g.ts"]);
        assert_eq!(of_kind("x.ts", source, Kind::Context), ["./f/*.ts", "./w/*.ts"]);
        assert_eq!(
            of_kind("x.ts", source, Kind::Unknown),
            [
                "import.meta.resolve(name)",
                "new URL('/root.ts', import.meta.url)",
                "new URL(name, import.meta.url)",
                "req(name)"
            ]
        );
    }

    #[test]
    fn aliases_of_require_load_modules() {
        let source = r#"
            const r = require
            r('./a')
            r(`./b/${x}.ts`)
            r(name)
            r.resolve('./c')
            let s = (require)
            s('./d')
            import { createRequire } from 'node:module'
            const req = createRequire(import.meta.url)
            const t = req
            t('./e')
            const { resolve } = require
            resolve('./skip')
            const u = require.cache
            u('./skip')
        "#;
        let names: Vec<String> = requests("x.ts", source).into_iter().map(|(request, _)| request).collect();
        assert_eq!(names, ["./a", "./c", "./d", "./e", "node:module"]);
        assert_eq!(of_kind("x.ts", source, Kind::Context), ["./b/*.ts"]);
        assert_eq!(of_kind("x.ts", source, Kind::Unknown), ["r(name)"]);
    }

    #[test]
    fn jsx_import_source_pragma() {
        let source = "/** @jsxImportSource preact */\nexport const A = () => <div />";
        assert_eq!(of_kind("x.tsx", source, Kind::JsxImportSource), ["preact"]);
        assert!(of_kind("x.tsx", "// @jsxImportSource\nexport {}", Kind::JsxImportSource).is_empty());
    }

    #[test]
    fn asset_paths_relative_to_the_module() {
        let source = r#"
            readFileSync(join(__dirname, 'prompt.md'))
            fs.readFileSync(path.resolve(import.meta.dirname, './templates', 'a.hbs'))
            new Worker(new URL('./worker.ts', import.meta.url))
            join(fileURLToPath(import.meta.url), '..', '..', 'bin', 'cli.js')
            join(__dirname, name)
            join(root, 'x')
            new URL('https://example.com', import.meta.url)
        "#;
        assert_eq!(
            of_kind("x.ts", source, Kind::File),
            ["./../bin/cli.js", "./prompt.md", "./templates/a.hbs", "./worker.ts"]
        );
    }

    #[test]
    fn component_script_blocks() {
        let vue = "<template><div/></template>\n<script setup lang=\"ts\">import { x } from './x'</script>\n<script>import y from './y.js'</script>";
        assert_eq!(requests("App.vue", vue), [("./x".to_owned(), false), ("./y.js".to_owned(), false)]);
        let generic = "<script setup lang=\"ts\" generic=\"T extends Record<string, number>\">\nimport { b } from './b'\nconst x: T = {} as T\n</script>";
        assert_eq!(requests("G.vue", generic), [("./b".to_owned(), false)]);
        assert!(of_kind("G.vue", generic, Kind::Unknown).is_empty());
        let external = "<template><div/></template>\n<script lang='ts' src=\"./a.ts\"></script><script src=./b.js />";
        assert_eq!(requests("S.vue", external), [("./a.ts".to_owned(), false), ("./b.js".to_owned(), false)]);
        let jsx = "<script setup lang=\"jsx\">\nimport { c } from './c'\nconst x = <div/>\n</script>";
        assert!(of_kind("J.vue", jsx, Kind::Unknown).is_empty());
        let astro = "---\nimport Layout from '../layouts/Base.astro'\n---\n<Layout />";
        assert_eq!(requests("page.astro", astro), [("../layouts/Base.astro".to_owned(), false)]);
        assert!(is_parseable(Path::new("Comp.svelte")));
    }
}
