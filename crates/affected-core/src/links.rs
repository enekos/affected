//! Declared dependencies that no import shows: generated code and its schema, a module that
//! only exists after a build, a template named by a string, a package built from another
//! repository.
//!
//! A link reads "a file that matches `from` depends on `to`". Patterns are globs relative to
//! `cwd` with named captures: `<name>` matches within one path segment, `<**name>` across
//! segments. A target repeats a capture, optionally recased (`<name|snake>`), and may keep
//! wildcards of its own.

use std::path::{Path, PathBuf};

use regex::{Captures, Regex};

use crate::{Error, tsconfig};

/// What makes a file depend on a link's targets.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkFrom {
    /// Files whose path matches the pattern.
    Files(String),
    /// Files importing a module specifier that matches the pattern. The request counts as
    /// resolved, so a module that only exists after a build is not an unknown.
    Import(String),
    /// Files whose path matches `files`, once per match of the regex `pattern` in their text.
    /// Targets read its groups as `$1` or, when named, `<name>`.
    Content { files: String, pattern: String },
}

/// A declared dependency: files matching `from` depend on every file matching a `to` target.
///
/// A target is relative to `cwd`; to the dependent file's directory when it starts with `./`
/// or `../`; or to another repository when it starts with `<repo>:` (see [`Repo`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub from: LinkFrom,
    pub to: Vec<String>,
}

impl Link {
    #[must_use]
    pub fn new(from: LinkFrom, to: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self { from, to: to.into_iter().map(Into::into).collect() }
    }

    /// A link as a config file writes it: `from` is a path pattern, `import` a module
    /// specifier pattern, and `from` with `match` reads the file's text with a regex.
    ///
    /// # Errors
    ///
    /// Neither or both of `from` and `import`, or `match` without `from`.
    pub fn from_parts(
        from: Option<String>,
        import: Option<String>,
        pattern: Option<String>,
        to: Vec<String>,
    ) -> Result<Self, String> {
        let from = match (from, import, pattern) {
            (Some(files), None, Some(pattern)) => LinkFrom::Content { files, pattern },
            (Some(files), None, None) => LinkFrom::Files(files),
            (None, Some(specifier), None) => LinkFrom::Import(specifier),
            (None, Some(_), Some(_)) => return Err("`match` reads files: pass `from`, not `import`".into()),
            _ => return Err("pass either `from` or `import`".into()),
        };
        Ok(Self { from, to })
    }
}

/// Another checkout whose changes can reach this one through `<name>:` link targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub name: String,
    /// The checkout, relative to `cwd`.
    pub path: PathBuf,
    /// Compare that checkout against the fork point of this ref; defaults to the analysis `base`.
    pub base: Option<String>,
    /// Its changed files, relative to `path`; replaces asking git.
    pub changed: Option<Vec<PathBuf>>,
}

impl Repo {
    #[must_use]
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self { name: name.into(), path: path.into(), base: None, changed: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    Same,
    Snake,
    Kebab,
    Camel,
    Pascal,
    Lower,
    Upper,
}

impl Case {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "snake" => Self::Snake,
            "kebab" => Self::Kebab,
            "camel" => Self::Camel,
            "pascal" => Self::Pascal,
            "lower" => Self::Lower,
            "upper" => Self::Upper,
            _ => return None,
        })
    }

    fn apply(self, value: &str) -> String {
        let capitalize = |word: &str| {
            let mut chars = word.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
        };
        match self {
            Self::Same => value.to_owned(),
            Self::Lower => value.to_lowercase(),
            Self::Upper => value.to_uppercase(),
            Self::Snake => words(value).join("_"),
            Self::Kebab => words(value).join("-"),
            Self::Pascal => words(value).iter().map(|word| capitalize(word)).collect(),
            Self::Camel => {
                let words = words(value);
                let mut words = words.iter();
                let first = words.next().cloned().unwrap_or_default();
                first + &words.map(|word| capitalize(word)).collect::<String>()
            }
        }
    }
}

/// Lowercase words of an identifier in any casing: `candidate_export`, `CandidateExport`
/// and `candidate-export` all give `[candidate, export]`.
fn words(value: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut previous_lower = false;
    for ch in value.chars() {
        if !ch.is_alphanumeric() {
            previous_lower = false;
            words.push(String::new());
            continue;
        }
        if words.is_empty() || (ch.is_uppercase() && previous_lower) {
            words.push(String::new());
        }
        previous_lower = ch.is_lowercase() || ch.is_numeric();
        if let Some(word) = words.last_mut() {
            word.extend(ch.to_lowercase());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

#[derive(Debug)]
enum Part {
    Text(String),
    Capture(String, Case),
    Group(usize),
}

#[derive(Debug)]
enum Base {
    Cwd,
    Importer,
    Repo(PathBuf),
}

#[derive(Debug)]
struct Template {
    base: Base,
    parts: Vec<Part>,
    glob: bool,
}

/// A link target for one dependent file: an absolute path, or a glob over absolute paths.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) path: PathBuf,
    pub(crate) glob: bool,
}

#[derive(Debug)]
struct Rule {
    pattern: Regex,
    content: Option<Regex>,
    to: Vec<Template>,
}

/// The compiled links of one analysis.
#[derive(Debug, Default)]
pub(crate) struct Links {
    cwd: PathBuf,
    files: Vec<Rule>,
    imports: Vec<Rule>,
}

const GLOB_CHARS: [char; 4] = ['*', '?', '[', '{'];

fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_alphanumeric() || ch == '_')
}

/// Translates a glob with captures into an anchored regex.
fn pattern_regex(pattern: &str) -> Result<Regex, String> {
    let mut regex = String::from("^");
    let mut rest = pattern;
    let mut braces = 0_usize;
    while let Some(ch) = rest.chars().next() {
        let after = rest.get(ch.len_utf8()..).unwrap_or_default();
        rest = after;
        match ch {
            '<' => {
                let (inner, tail) = after.split_once('>').ok_or("unclosed `<`")?;
                let (name, deep) = inner.strip_prefix("**").map_or((inner, false), |name| (name, true));
                if !is_name(name) {
                    return Err(format!("`<{inner}>` is not a capture name"));
                }
                rest = tail;
                match (deep, tail.strip_prefix('/')) {
                    // Zero directories is a match, as with `**/`.
                    (true, Some(tail)) => {
                        regex.push_str(&format!("(?:(?P<{name}>.*)/)?"));
                        rest = tail;
                    }
                    (true, None) => regex.push_str(&format!("(?P<{name}>.*)")),
                    (false, _) => regex.push_str(&format!("(?P<{name}>[^/]+)")),
                }
            }
            '*' => match after.strip_prefix('*') {
                Some(tail) => match tail.strip_prefix('/') {
                    Some(tail) => {
                        regex.push_str("(?:.*/)?");
                        rest = tail;
                    }
                    None => {
                        regex.push_str(".*");
                        rest = tail;
                    }
                },
                None => regex.push_str("[^/]*"),
            },
            '?' => regex.push_str("[^/]"),
            '[' => {
                let (class, tail) = after.split_once(']').ok_or("unclosed `[`")?;
                let (negated, class) = class.strip_prefix('!').map_or((false, class), |class| (true, class));
                regex.push('[');
                if negated {
                    regex.push('^');
                }
                regex.push_str(&class.replace('\\', "\\\\").replace('[', "\\["));
                regex.push(']');
                rest = tail;
            }
            '{' => {
                braces += 1;
                regex.push_str("(?:");
            }
            '}' if braces > 0 => {
                braces -= 1;
                regex.push(')');
            }
            ',' if braces > 0 => regex.push('|'),
            other => regex.push_str(&regex::escape(other.encode_utf8(&mut [0; 4]))),
        }
    }
    if braces > 0 {
        return Err("unclosed `{`".into());
    }
    regex.push('$');
    Regex::new(&regex).map_err(|error| error.to_string())
}

fn has_capture(regex: &Regex, name: &str) -> bool {
    regex.capture_names().flatten().any(|known| known == name)
}

impl Template {
    fn parse(
        text: &str,
        repos: &[(String, PathBuf)],
        pattern: &Regex,
        content: Option<&Regex>,
    ) -> Result<Self, String> {
        let (base, mut rest) = match text.split_once(':') {
            // One letter is a Windows drive.
            Some((name, rest)) if name.len() > 1 && !name.contains(['/', '<', '$']) => {
                let known = repos.iter().find(|(known, _)| known == name);
                let (_, path) = known.ok_or_else(|| format!("`{name}` is not in `repos`"))?;
                (Base::Repo(path.clone()), rest)
            }
            _ if text.starts_with("./") || text.starts_with("../") => (Base::Importer, text),
            _ => (Base::Cwd, text),
        };
        let mut parts = Vec::new();
        let mut literal = String::new();
        while let Some(ch) = rest.chars().next() {
            let after = rest.get(ch.len_utf8()..).unwrap_or_default();
            rest = after;
            let digits = after.len() - after.trim_start_matches(|digit: char| digit.is_ascii_digit()).len();
            let part = match ch {
                '<' => {
                    let (inner, tail) = after.split_once('>').ok_or("unclosed `<`")?;
                    let (name, case) = match inner.split_once('|') {
                        Some((name, case)) => {
                            (name, Case::parse(case).ok_or_else(|| format!("unknown case `{case}`"))?)
                        }
                        None => (inner, Case::Same),
                    };
                    if !has_capture(pattern, name) && !content.is_some_and(|content| has_capture(content, name)) {
                        return Err(format!("`<{name}>` is not captured by the pattern"));
                    }
                    rest = tail;
                    Part::Capture(name.to_owned(), case)
                }
                '$' if digits > 0 => {
                    let (number, tail) = after.split_at_checked(digits).ok_or("invalid group")?;
                    let group: usize = number.parse().map_err(|_| format!("invalid group `${number}`"))?;
                    if content.is_none_or(|content| group >= content.captures_len()) {
                        return Err(format!("`${group}` is not a group of `match`"));
                    }
                    rest = tail;
                    Part::Group(group)
                }
                other => {
                    literal.push(other);
                    continue;
                }
            };
            if !literal.is_empty() {
                parts.push(Part::Text(std::mem::take(&mut literal)));
            }
            parts.push(part);
        }
        if !literal.is_empty() {
            parts.push(Part::Text(literal));
        }
        let glob = parts.iter().any(|part| matches!(part, Part::Text(text) if text.contains(GLOB_CHARS)));
        Ok(Self { base, parts, glob })
    }

    fn render(&self, cwd: &Path, importer: &Path, path: &Captures<'_>, content: Option<&Captures<'_>>) -> Target {
        let named = |name: &str| content.and_then(|c| c.name(name)).or_else(|| path.name(name));
        let mut pattern = String::new();
        for part in &self.parts {
            let value = match part {
                Part::Text(text) => {
                    pattern.push_str(text);
                    continue;
                }
                Part::Capture(name, case) => case.apply(named(name).map_or("", |m| m.as_str())),
                Part::Group(group) => content.and_then(|c| c.get(*group)).map_or("", |m| m.as_str()).to_owned(),
            };
            // A captured `[id]` is a file name, not a character class.
            for ch in value.chars() {
                if self.glob && GLOB_CHARS.contains(&ch) {
                    pattern.extend(['[', ch, ']']);
                } else {
                    pattern.push(ch);
                }
            }
        }
        let dir = match &self.base {
            Base::Cwd => cwd,
            Base::Importer => importer.parent().unwrap_or(cwd),
            Base::Repo(path) => path,
        };
        Target { path: tsconfig::normalize(&dir.join(pattern)), glob: self.glob }
    }
}

impl Links {
    /// `repos` are the named checkouts `<repo>:` targets resolve against, as absolute paths.
    pub(crate) fn compile(links: &[Link], repos: &[(String, PathBuf)], cwd: &Path) -> Result<Self, Error> {
        let mut compiled = Self { cwd: cwd.to_path_buf(), ..Self::default() };
        for (index, link) in links.iter().enumerate() {
            let invalid = |message: String| Error::Link { index, message };
            let (pattern, content) = match &link.from {
                LinkFrom::Files(pattern) | LinkFrom::Import(pattern) => (pattern, None),
                LinkFrom::Content { files, pattern } => {
                    (files, Some(Regex::new(pattern).map_err(|error| invalid(error.to_string()))?))
                }
            };
            let pattern = pattern_regex(pattern).map_err(invalid)?;
            if link.to.is_empty() {
                return Err(invalid("`to` is empty".into()));
            }
            let to = link
                .to
                .iter()
                .map(|target| Template::parse(target, repos, &pattern, content.as_ref()).map_err(invalid))
                .collect::<Result<_, _>>()?;
            let rule = Rule { pattern, content, to };
            match link.from {
                LinkFrom::Import(_) => compiled.imports.push(rule),
                LinkFrom::Files(_) | LinkFrom::Content { .. } => compiled.files.push(rule),
            }
        }
        Ok(compiled)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.imports.is_empty()
    }

    /// The targets `file` depends on by its path and, for content links, its text.
    pub(crate) fn of_file(&self, file: &Path, read: impl Fn() -> Option<String>) -> Vec<Target> {
        let path = crate::relative(&self.cwd, file);
        let mut targets = Vec::new();
        let mut text: Option<Option<String>> = None;
        for rule in &self.files {
            let Some(captures) = rule.pattern.captures(&path) else { continue };
            let Some(content) = &rule.content else {
                targets.extend(rule.to.iter().map(|to| to.render(&self.cwd, file, &captures, None)));
                continue;
            };
            let Some(text) = text.get_or_insert_with(&read) else { continue };
            for found in content.captures_iter(text) {
                targets.extend(rule.to.iter().map(|to| to.render(&self.cwd, file, &captures, Some(&found))));
            }
        }
        targets
    }

    /// The targets a module request stands for, or `None` when no link names it.
    pub(crate) fn of_import(&self, file: &Path, request: &str) -> Option<Vec<Target>> {
        let mut targets = None;
        for rule in &self.imports {
            if let Some(captures) = rule.pattern.captures(request) {
                targets
                    .get_or_insert_with(Vec::new)
                    .extend(rule.to.iter().map(|to| to.render(&self.cwd, file, &captures, None)));
            }
        }
        targets
    }
}

impl Target {
    /// The deepest directory every match lives under; the path itself without wildcards.
    pub(crate) fn prefix(&self) -> PathBuf {
        if !self.glob {
            return self.path.clone();
        }
        self.path.components().take_while(|part| !part.as_os_str().to_string_lossy().contains(GLOB_CHARS)).collect()
    }

    /// `*` stays within one path segment, `**` crosses them.
    pub(crate) fn matcher(&self) -> Option<globset::GlobMatcher> {
        let text = self.path.to_string_lossy().replace('\\', "/");
        Some(globset::GlobBuilder::new(&text).literal_separator(true).build().ok()?.compile_matcher())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(from: LinkFrom, to: &[&str]) -> Link {
        Link::new(from, to.iter().copied())
    }

    fn targets(links: &[Link], file: &str, text: &str) -> Vec<String> {
        let compiled = Links::compile(links, &[("data".into(), "/data".into())], Path::new("/repo")).unwrap();
        let found = compiled.of_file(&Path::new("/repo").join(file), || Some(text.to_owned()));
        found.iter().map(|target| target.path.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn captures_carry_into_the_target_recased() {
        let links = [link(
            LinkFrom::Files("server/generated/proto/<**dir>/<name>.ts".into()),
            &["proto/<dir>/<name|snake>.proto"],
        )];
        assert_eq!(
            targets(&links, "server/generated/proto/admin/CandidateExport.ts", ""),
            ["/repo/proto/admin/candidate_export.proto"]
        );
        assert_eq!(targets(&links, "server/generated/proto/Actor.ts", ""), ["/repo/proto/actor.proto"]);
        assert!(targets(&links, "server/other/Actor.ts", "").is_empty());
    }

    #[test]
    fn a_target_is_relative_to_cwd_the_importer_or_a_repo() {
        let links = [link(
            LinkFrom::Files("src/<**dir>/<name>.test.ts".into()),
            &["./__snapshots__/<name>.test.ts.snap", "fixtures/<name>/**", "data:proto/**"],
        )];
        let compiled = Links::compile(&links, &[("data".into(), "/data".into())], Path::new("/repo")).unwrap();
        let found = compiled.of_file(Path::new("/repo/src/a/b/x.test.ts"), || None);
        let seen: Vec<_> = found.iter().map(|t| (t.path.to_string_lossy().into_owned(), t.glob)).collect();
        assert_eq!(
            seen,
            [
                ("/repo/src/a/b/__snapshots__/x.test.ts.snap".to_owned(), false),
                ("/repo/fixtures/x/**".to_owned(), true),
                ("/data/proto/**".to_owned(), true),
            ]
        );
    }

    #[test]
    fn content_matches_give_one_target_each() {
        let links = [link(
            LinkFrom::Content { files: "emails/**/*.ejs".into(), pattern: r#"include\(['"]([^'"]+)"#.into() },
            &["emails/$1.ejs"],
        )];
        let text = "<%- include('layout/header') %>\n<%- include(\"layout/footer\") %>";
        assert_eq!(
            targets(&links, "emails/candidates/login/index.ejs", text),
            ["/repo/emails/layout/header.ejs", "/repo/emails/layout/footer.ejs"]
        );
    }

    #[test]
    fn an_import_link_matches_the_request() {
        let links = [link(LinkFrom::Import("{#,@}avro/<kind>{,/**}".into()), &["schemas/avro/<kind>/**"])];
        let compiled = Links::compile(&links, &[], Path::new("/repo")).unwrap();
        let found = compiled.of_import(Path::new("/repo/a.ts"), "#avro/events").unwrap();
        assert_eq!(found, [Target { path: "/repo/schemas/avro/events/**".into(), glob: true }]);
        assert_eq!(found[0].prefix(), Path::new("/repo/schemas/avro/events"));
        assert!(compiled.of_import(Path::new("/repo/a.ts"), "@avro/commands/Foo").is_some());
        assert!(compiled.of_import(Path::new("/repo/a.ts"), "avro").is_none());
    }

    #[test]
    fn a_captured_glob_character_is_literal() {
        let links = [link(LinkFrom::Files("pages/<name>.tsx".into()), &["data/<name>/*.json"])];
        let compiled = Links::compile(&links, &[], Path::new("/repo")).unwrap();
        let found = compiled.of_file(Path::new("/repo/pages/[id].tsx"), || None);
        assert_eq!(found[0].path, Path::new("/repo/data/[[]id]/*.json"));
        assert!(found[0].matcher().unwrap().is_match("/repo/data/[id]/a.json"));
        assert_eq!(found[0].prefix(), Path::new("/repo/data"));
    }

    #[test]
    fn words_split_on_case_and_separators() {
        assert_eq!(words("CandidateExport"), ["candidate", "export"]);
        assert_eq!(words("pipeline_applications"), ["pipeline", "applications"]);
        assert_eq!(words("oauth2Token"), ["oauth2", "token"]);
        assert_eq!(Case::Pascal.apply("candidate_export"), "CandidateExport");
        assert_eq!(Case::Camel.apply("candidate-export"), "candidateExport");
        assert_eq!(Case::Kebab.apply("CandidateExport"), "candidate-export");
    }

    #[test]
    fn mistakes_name_the_link() {
        let error =
            |from: LinkFrom, to: &[&str]| Links::compile(&[link(from, to)], &[], Path::new("/repo")).unwrap_err();
        let message = error(LinkFrom::Files("a/<name>.ts".into()), &["b/<nmae>.ts"]).to_string();
        assert_eq!(message, "invalid link 0: `<nmae>` is not captured by the pattern");
        assert!(error(LinkFrom::Files("a/<na me>.ts".into()), &["b"]).to_string().contains("not a capture name"));
        assert!(error(LinkFrom::Files("a/*.ts".into()), &["b/$1"]).to_string().contains("`$1` is not a group"));
        assert!(error(LinkFrom::Files("a/*.ts".into()), &["b/<x|shout>"]).to_string().contains("unknown case"));
        assert!(
            error(LinkFrom::Content { files: "a".into(), pattern: "(".into() }, &["b"]).to_string().contains("link 0")
        );
        assert!(error(LinkFrom::Files("a".into()), &[]).to_string().contains("`to` is empty"));
        assert!(error(LinkFrom::Files("a".into()), &["dta:proto/**"]).to_string().contains("`dta` is not in `repos`"));
    }
}
