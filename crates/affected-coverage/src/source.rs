//! Source files, read and analysed once however many reports mention them.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use rustc_hash::FxHashMap;

use crate::MAX_SOURCE_BYTES;
use crate::syntax::Syntax;

#[derive(Debug)]
pub(crate) struct Source {
    pub text: String,
    pub syntax: Syntax,
    pub modified: Option<SystemTime>,
}

type Cell = Arc<OnceLock<Option<Arc<Source>>>>;

#[derive(Debug, Default)]
pub(crate) struct Sources {
    files: Mutex<FxHashMap<PathBuf, Cell>>,
}

impl Sources {
    /// The file at `path`, or `None` when it is missing, too large or not UTF-8.
    pub(crate) fn get(&self, path: &Path) -> Option<Arc<Source>> {
        let cell = {
            let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(files.entry(path.to_owned()).or_default())
        };
        // Parsed outside the lock: other files load meanwhile.
        cell.get_or_init(|| {
            let (text, modified) = read(path)?;
            let syntax = Syntax::new(path, &text);
            Some(Arc::new(Source { text, syntax, modified }))
        })
        .clone()
    }
}

fn read(path: &Path) -> Option<(String, Option<SystemTime>)> {
    let file = fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_SOURCE_BYTES + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= MAX_SOURCE_BYTES).then(|| (text, metadata.modified().ok()))
}
