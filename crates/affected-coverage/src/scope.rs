//! Which files a report is about.

use std::path::Path;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

use crate::Error;

/// What a test run loads without it being the code under test.
const NOT_UNDER_TEST: &[&str] = &[
    "**/node_modules/**",
    "**/coverage/**",
    "**/test/**",
    "**/tests/**",
    "**/__tests__/**",
    "**/__mocks__/**",
    "**/*.test.*",
    "**/*.spec.*",
    "**/*-test.*",
    "**/*_test.*",
    "**/*.config.*",
    "**/*.d.ts",
    "**/*.d.mts",
    "**/*.d.cts",
];

const SOURCE_EXTENSIONS: &[&str] = &["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts"];

/// Whether `path` is JavaScript or TypeScript by its extension.
pub(crate) fn is_source(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| SOURCE_EXTENSIONS.contains(&extension))
}

#[derive(Debug)]
pub(crate) struct Scope {
    include: Option<GlobSet>,
    exclude: GlobSet,
    not_under_test: GlobSet,
}

impl Scope {
    pub(crate) fn new(include: &[String], exclude: &[String]) -> Result<Self, Error> {
        let defaults: Vec<String> = NOT_UNDER_TEST.iter().map(|pattern| (*pattern).to_owned()).collect();
        Ok(Self {
            include: if include.is_empty() { None } else { Some(globs(include)?) },
            exclude: globs(exclude)?,
            not_under_test: globs(&defaults)?,
        })
    }

    /// Whether the filters given by the user keep the file. Applies to every report.
    pub(crate) fn allows(&self, relative: &str) -> bool {
        !self.exclude.is_match(relative) && self.include.as_ref().is_none_or(|include| include.is_match(relative))
    }

    /// Whether to measure a file no report chose itself: raw V8 output lists everything a
    /// process loaded, tests and dependencies included. An explicit include overrides the guess.
    pub(crate) fn measures(&self, relative: &str) -> bool {
        self.allows(relative) && (self.include.is_some() || !self.not_under_test.is_match(relative))
    }
}

fn globs(patterns: &[String]) -> Result<GlobSet, Error> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
        // A directory name covers what is under it.
        for pattern in [pattern.to_owned(), format!("{pattern}/**")] {
            let glob = GlobBuilder::new(&pattern).literal_separator(false).build();
            set.add(glob.map_err(|error| Error::Usage(format!("bad glob '{pattern}': {error}")))?);
        }
    }
    set.build().map_err(|error| Error::Usage(format!("bad glob: {error}")))
}

#[cfg(test)]
mod tests {
    use super::Scope;

    #[test]
    fn tests_and_dependencies_are_not_measured_unless_asked_for() {
        let scope = Scope::new(&[], &["src/generated".to_owned()]).expect("globs");
        assert!(scope.measures("src/a.ts"));
        assert!(!scope.measures("src/a.test.ts"));
        assert!(!scope.measures("node_modules/x/index.js"));
        assert!(!scope.measures("packages/a/__tests__/helper.ts"));
        assert!(!scope.measures("src/generated/api.ts"));
        assert!(scope.allows("src/a.test.ts"));
        assert!(!scope.allows("src/generated/api.ts"));

        let scope = Scope::new(&["test".to_owned()], &[]).expect("globs");
        assert!(scope.measures("test/helper.ts"));
        assert!(!scope.measures("src/a.ts"));
    }
}
