use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use oxc_resolver::{FileMetadata, FileSystem, FileSystemOs, ResolveError};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::git::{CatFile, Git};

/// A file tree the graph is built from: the working tree on disk or a git revision.
pub(crate) trait Source: FileSystem + Clone + 'static {
    /// Every file below `dir`, recursively, skipping `node_modules`.
    fn files_under(&self, dir: &Path) -> Vec<PathBuf>;

    /// Whether `path` has the same contents here as in the working tree.
    fn matches_disk(&self, path: &Path) -> bool;

    /// Whether this tree tracks a file or directory at `path`; `None` when it cannot tell,
    /// as the working tree cannot without asking git.
    fn is_tracked(&self, path: &Path) -> Option<bool>;

    /// The spelling this tree keeps for `path`, below `root`, when it differs from `path` only
    /// in letter case: a case-insensitive filesystem opens a file under either.
    fn spelling(&self, root: &Path, path: &Path) -> Option<PathBuf>;
}

/// Whether the filesystem holding `dir` opens an entry of it under a name that differs only
/// in letter case, as macOS and Windows do by default.
pub(crate) fn folds_case(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else { return false };
    let names: FxHashSet<OsString> = entries.flatten().map(|entry| entry.file_name()).collect();
    names.iter().filter_map(|name| name.to_str()).any(|name| {
        let flipped: String = name
            .chars()
            .map(|c| if c.is_ascii_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() })
            .collect();
        flipped != name && !names.contains(OsString::from(&flipped).as_os_str()) && dir.join(flipped).exists()
    })
}

/// The working tree.
#[derive(Clone)]
pub(crate) struct Disk {
    fs: FileSystemOs,
    /// Each directory's entry names, read once by [`Source::spelling`].
    names: Arc<Mutex<FxHashMap<PathBuf, Arc<FxHashSet<OsString>>>>>,
}

impl Disk {
    pub(crate) fn new() -> Self {
        Self { fs: <FileSystemOs as FileSystem>::new(), names: Arc::default() }
    }

    fn names(&self, dir: &Path) -> Arc<FxHashSet<OsString>> {
        // Poison means another reader panicked; the map still only holds complete listings.
        if let Some(names) = self.names.lock().unwrap_or_else(PoisonError::into_inner).get(dir) {
            return Arc::clone(names);
        }
        let names: Arc<FxHashSet<OsString>> = Arc::new(
            fs::read_dir(dir)
                .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
                .unwrap_or_default(),
        );
        self.names.lock().unwrap_or_else(PoisonError::into_inner).insert(dir.to_path_buf(), Arc::clone(&names));
        names
    }
}

impl FileSystem for Disk {
    fn new() -> Self {
        Self::new()
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.fs.read(path)
    }
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        self.fs.read_to_string(path)
    }
    fn metadata(&self, path: &Path) -> io::Result<FileMetadata> {
        self.fs.metadata(path)
    }
    /// On Windows the resolver reports a missing file as an HRESULT whose kind is not
    /// `NotFound`; std's error for the same path keeps the kind callers match on.
    fn symlink_metadata(&self, path: &Path) -> io::Result<FileMetadata> {
        self.fs.symlink_metadata(path).map_err(|error| fs::symlink_metadata(path).err().unwrap_or(error))
    }
    /// A link reads as its real path: a target spelled through another symlink (macOS `/var`)
    /// or a Windows 8.3 short name still lands inside the canonical root.
    fn read_link(&self, path: &Path) -> Result<PathBuf, ResolveError> {
        dunce::canonicalize(path).or_else(|_| self.fs.read_link(path))
    }
    /// Without the `\\?\` verbatim prefix on Windows, so resolved paths compare equal to git's.
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        self.fs.canonicalize(path).map(|canonical| dunce::simplified(&canonical).to_path_buf())
    }
}

impl Source for Disk {
    fn files_under(&self, dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(current) = pending.pop() {
            let Ok(entries) = fs::read_dir(&current) else { continue };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else { continue };
                let path = entry.path();
                if kind.is_dir() {
                    if entry.file_name() != "node_modules" && entry.file_name() != ".git" {
                        pending.push(path);
                    }
                } else if kind.is_file() || (kind.is_symlink() && path.is_file()) {
                    files.push(path);
                }
            }
        }
        files
    }

    fn matches_disk(&self, _path: &Path) -> bool {
        true
    }

    fn is_tracked(&self, _path: &Path) -> Option<bool> {
        None
    }

    fn spelling(&self, root: &Path, path: &Path) -> Option<PathBuf> {
        let mut spelled = root.to_path_buf();
        let mut differs = false;
        for part in path.strip_prefix(root).ok()?.components() {
            let name = part.as_os_str();
            let names = self.names(&spelled);
            if names.contains(name) {
                spelled.push(name);
                continue;
            }
            let folded = name.to_str()?.to_lowercase();
            let found =
                names.iter().find(|other| other.to_str().is_some_and(|other| other.to_lowercase() == folded))?;
            spelled.push(found);
            differs = true;
        }
        differs.then_some(spelled)
    }
}

/// A committed tree, read straight from the object database without a checkout.
#[derive(Clone)]
pub(crate) struct GitTree(Arc<TreeIndex>);

struct TreeIndex {
    root: PathBuf,
    blobs: FxHashMap<PathBuf, Box<str>>,
    dirs: FxHashSet<PathBuf>,
    links: FxHashMap<PathBuf, PathBuf>,
    /// Submodule paths. Their files live in another repository's objects, so they are read
    /// from the submodule's checkout; a changed gitlink counts every file below it changed.
    gitlinks: FxHashSet<PathBuf>,
    /// Paths whose working-tree contents differ from this revision; the rest are read from disk.
    differs: FxHashSet<PathBuf>,
    objects: Option<CatFile>,
}

impl GitTree {
    /// `differs` lists the paths that changed between `revision` and the working tree.
    pub(crate) fn load(git: &Git, revision: &str, differs: FxHashSet<PathBuf>) -> Result<Self, crate::Error> {
        let mut blobs = FxHashMap::default();
        let mut dirs = FxHashSet::default();
        dirs.insert(git.root().to_path_buf());
        let objects = git.cat_file();
        let mut links = FxHashMap::default();
        let mut gitlinks = FxHashSet::default();
        for blob in git.ls_tree(revision)? {
            let absolute = git.root().join(&blob.path);
            if blob.link {
                let bytes =
                    objects.read(&blob.oid).map_err(|source| crate::Error::Io { path: absolute.clone(), source })?;
                let target = String::from_utf8(bytes).map_err(|e| crate::Error::Io {
                    path: absolute.clone(),
                    source: io::Error::new(io::ErrorKind::InvalidData, e),
                })?;
                links.insert(absolute.clone(), PathBuf::from(target));
            }
            let mut parent = absolute.parent();
            while let Some(dir) = parent {
                if !dirs.insert(dir.to_path_buf()) {
                    break;
                }
                parent = dir.parent();
            }
            if blob.gitlink {
                dirs.insert(absolute.clone());
                gitlinks.insert(absolute);
            } else {
                blobs.insert(absolute, blob.oid);
            }
        }
        let objects = Some(objects);
        Ok(Self(Arc::new(TreeIndex { root: git.root().to_path_buf(), blobs, dirs, links, gitlinks, differs, objects })))
    }

    fn follow(&self, path: &Path) -> io::Result<PathBuf> {
        let mut path = path.to_owned();
        if self.0.links.is_empty() {
            return Ok(path);
        }
        for _ in 0..40 {
            let Some((link, target)) = path.ancestors().find_map(|part| self.0.links.get_key_value(part)) else {
                return Ok(path);
            };
            let rest = path.strip_prefix(link).map_err(io::Error::other)?;
            path = crate::tsconfig::normalize(&link.parent().unwrap_or(&self.0.root).join(target).join(rest));
            if !path.starts_with(&self.0.root) {
                return Err(Self::not_found(&path));
            }
        }
        Err(io::Error::other("symlink cycle or excessive link depth"))
    }

    fn not_found(path: &Path) -> io::Error {
        io::Error::new(io::ErrorKind::NotFound, path.display().to_string())
    }

    /// Whether `path` is read from the working tree: an installed package, or a submodule
    /// file this repository's objects do not hold. A file the checkout lacks fails to
    /// resolve and is reported as unknown.
    fn on_disk(&self, path: &Path) -> bool {
        is_installed(path)
            || (!self.0.gitlinks.is_empty() && path.ancestors().any(|part| self.0.gitlinks.contains(part)))
    }
}

/// Installed packages are not in git. Paths through `node_modules` are read from the
/// working tree's install, so workspace packages and package configs still resolve; a
/// symlinked workspace package canonicalizes back into the tree.
fn is_installed(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == "node_modules")
}

impl FileSystem for GitTree {
    fn new() -> Self {
        Self(Arc::new(TreeIndex {
            root: PathBuf::new(),
            blobs: FxHashMap::default(),
            dirs: FxHashSet::default(),
            links: FxHashMap::default(),
            gitlinks: FxHashSet::default(),
            differs: FxHashSet::default(),
            objects: None,
        }))
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if self.on_disk(path) {
            return fs::read(path);
        }
        let owned = self.follow(path)?;
        let path = owned.as_path();
        let object = self.0.blobs.get(path).ok_or_else(|| Self::not_found(path))?;
        if self.matches_disk(path) {
            return fs::read(path);
        }
        let objects = self.0.objects.as_ref().ok_or_else(|| Self::not_found(path))?;
        objects.read(object)
    }
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        String::from_utf8(self.read(path)?).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
    fn metadata(&self, path: &Path) -> io::Result<FileMetadata> {
        if self.on_disk(path) {
            return Disk::new().metadata(path);
        }
        let owned = self.follow(path)?;
        let path = owned.as_path();
        if self.0.blobs.contains_key(path) {
            Ok(FileMetadata::new(true, false, false))
        } else if self.0.dirs.contains(path) {
            Ok(FileMetadata::new(false, true, false))
        } else {
            Err(Self::not_found(path))
        }
    }
    fn symlink_metadata(&self, path: &Path) -> io::Result<FileMetadata> {
        if self.on_disk(path) {
            return Disk::new().symlink_metadata(path);
        }
        if self.0.links.contains_key(path) {
            return Ok(FileMetadata::new(false, false, true));
        }
        self.metadata(path)
    }
    fn read_link(&self, path: &Path) -> Result<PathBuf, ResolveError> {
        if self.on_disk(path) {
            return Disk::new().read_link(path);
        }
        self.0.links.get(path).cloned().ok_or_else(|| ResolveError::from(Self::not_found(path)))
    }
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        if self.on_disk(path) {
            return Disk::new().canonicalize(path);
        }
        self.metadata(path)?;
        self.follow(path)
    }
}

impl Source for GitTree {
    fn files_under(&self, dir: &Path) -> Vec<PathBuf> {
        if !dir.starts_with(&self.0.root) {
            return Vec::new();
        }
        self.0
            .blobs
            .keys()
            .filter(|path| path.starts_with(dir) && !path.components().any(|part| part.as_os_str() == "node_modules"))
            .cloned()
            .collect()
    }

    fn matches_disk(&self, path: &Path) -> bool {
        !self.0.links.contains_key(path) && !self.0.differs.contains(path)
    }

    fn is_tracked(&self, path: &Path) -> Option<bool> {
        Some(self.0.blobs.contains_key(path) || self.0.dirs.contains(path))
    }

    /// Lookups are exact, so a path read from here is already spelled as committed.
    fn spelling(&self, _root: &Path, _path: &Path) -> Option<PathBuf> {
        None
    }
}
