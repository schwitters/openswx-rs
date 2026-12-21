//! External document reference resolution with caching and cross-platform
//! Windows-path filename fallback.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use openswx::{Document, SwxDocument};

use crate::config::PathSubstitution;

/// Abstraction for resolving referenced SolidWorks documents by path.
pub trait DocumentResolver {
    /// Resolves `reference_path` (which may be a Windows path stored inside a
    /// SolidWorks file) relative to `parent_dir`, returning the resolved path
    /// and parsed [`Document`] if found.
    fn resolve(
        &mut self,
        reference_path: &str,
        parent_dir: Option<&Path>,
    ) -> Option<(PathBuf, Document)>;
}

/// Filesystem-backed [`DocumentResolver`] with prefix substitutions and caching.
#[derive(Debug, Default)]
pub struct FileSystemResolver {
    search_dirs: Vec<PathBuf>,
    substitutions: Vec<PathSubstitution>,
    cache: BTreeMap<PathBuf, Document>,
}

impl FileSystemResolver {
    /// Creates a resolver with additional directories to search for referenced files.
    #[must_use]
    pub fn new(search_dirs: Vec<PathBuf>) -> Self {
        Self {
            search_dirs,
            substitutions: Vec::new(),
            cache: BTreeMap::new(),
        }
    }

    /// Creates a resolver with both prefix substitution rules and fallback search directories.
    #[must_use]
    pub fn with_substitutions(
        search_dirs: Vec<PathBuf>,
        substitutions: Vec<PathSubstitution>,
    ) -> Self {
        Self {
            search_dirs,
            substitutions,
            cache: BTreeMap::new(),
        }
    }

    fn load_cached(&mut self, path: &Path) -> Option<(PathBuf, Document)> {
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(doc) = self.cache.get(&key) {
            return Some((key, doc.clone()));
        }
        let swx = SwxDocument::open(&key).ok()?;
        let doc = swx.into_doc();
        self.cache.insert(key.clone(), doc.clone());
        Some((key, doc))
    }

    fn find_candidate(&self, reference_path: &str, parent_dir: Option<&Path>) -> Option<PathBuf> {
        let direct = Path::new(reference_path);
        if direct.is_file() {
            return Some(direct.to_path_buf());
        }
        if let Some(found) = apply_substitutions(reference_path, &self.substitutions) {
            return Some(found);
        }
        let file_name = extract_filename(reference_path)?;
        if let Some(dir) = parent_dir
            && let Some(found) = find_in_dir_ci(dir, file_name)
        {
            return Some(found);
        }
        for dir in &self.search_dirs {
            if let Some(found) = find_in_dir_recursive_ci(dir, file_name, 0) {
                return Some(found);
            }
        }
        None
    }
}

fn apply_substitutions(reference_path: &str, rules: &[PathSubstitution]) -> Option<PathBuf> {
    let norm_ref = reference_path.replace('\\', "/");
    let lower_ref = norm_ref.to_ascii_lowercase();
    for rule in rules {
        let norm_prefix = rule.windows_prefix.replace('\\', "/");
        let lower_prefix = norm_prefix.to_ascii_lowercase();
        let trimmed_prefix = lower_prefix.trim_end_matches('/');
        if trimmed_prefix.is_empty() || !lower_ref.starts_with(trimmed_prefix) {
            continue;
        }
        let rest = norm_ref
            .get(trimmed_prefix.len()..)
            .unwrap_or("")
            .trim_start_matches('/');
        let candidate = Path::new(&rule.local_prefix).join(rest);
        if candidate.is_file() {
            return Some(candidate);
        }
        if let Some(ci) = resolve_case_insensitive(&candidate) {
            return Some(ci);
        }
    }
    None
}

fn resolve_case_insensitive(path: &Path) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::RootDir => current.push("/"),
            std::path::Component::Prefix(p) => current.push(p.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => current.push(".."),
            std::path::Component::Normal(seg) => {
                let exact = current.join(seg);
                if exact.exists() {
                    current = exact;
                    continue;
                }
                let target = seg.to_str()?;
                let matched = std::fs::read_dir(&current)
                    .ok()?
                    .flatten()
                    .map(|e| e.path())
                    .find(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.eq_ignore_ascii_case(target))
                    })?;
                current = matched;
            }
        }
    }
    current.is_file().then_some(current)
}

impl DocumentResolver for FileSystemResolver {
    fn resolve(
        &mut self,
        reference_path: &str,
        parent_dir: Option<&Path>,
    ) -> Option<(PathBuf, Document)> {
        let path = self.find_candidate(reference_path, parent_dir)?;
        self.load_cached(&path)
    }
}

/// Extracts the filename component from either a Windows (`\`) or POSIX (`/`) path.
pub(crate) fn extract_filename(path: &str) -> Option<&str> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let name = trimmed.rsplit(['\\', '/']).next()?;
    (!name.is_empty()).then_some(name)
}

fn find_in_dir_ci(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let direct = dir.join(target_name);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.eq_ignore_ascii_case(target_name)
        {
            return Some(path);
        }
    }
    None
}

fn find_in_dir_recursive_ci(dir: &Path, target_name: &str, depth: usize) -> Option<PathBuf> {
    const MAX_SEARCH_DEPTH: usize = 6;
    if depth > MAX_SEARCH_DEPTH {
        return None;
    }
    if let Some(found) = find_in_dir_ci(dir, target_name) {
        return Some(found);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && let Some(found) =
                find_in_dir_recursive_ci(&path, target_name, depth.saturating_add(1))
        {
            return Some(found);
        }
    }
    None
}

/// In-memory [`DocumentResolver`] useful for deterministic unit tests.
#[derive(Debug, Default)]
pub struct InMemoryResolver {
    docs: BTreeMap<String, Document>,
}

impl InMemoryResolver {
    /// Registers a document by filename or full path (matched case-insensitively).
    pub fn insert(&mut self, path_or_name: impl Into<String>, doc: Document) {
        let raw = path_or_name.into();
        let key = extract_filename(&raw).unwrap_or(&raw).to_ascii_lowercase();
        self.docs.insert(key, doc);
    }
}

impl DocumentResolver for InMemoryResolver {
    fn resolve(
        &mut self,
        reference_path: &str,
        _parent_dir: Option<&Path>,
    ) -> Option<(PathBuf, Document)> {
        let name = extract_filename(reference_path)?;
        let doc = self.docs.get(&name.to_ascii_lowercase())?.clone();
        Some((PathBuf::from(reference_path), doc))
    }
}
