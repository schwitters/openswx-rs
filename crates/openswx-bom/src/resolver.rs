//! External document reference resolution with caching, relative-path support,
//! directory-boundary substitutions, and explicit error reporting.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use openswx::{Document, SwxDocument};

use crate::config::PathSubstitution;

/// A resolved SolidWorks document together with its canonicalized filesystem path.
#[derive(Debug, Clone)]
pub struct ResolvedDocument {
    /// Resolved filesystem (or virtual) path of the document.
    pub path: PathBuf,
    /// Shared parsed [`Document`] (cheaply cloned from cache via [`Arc`]).
    pub document: Arc<Document>,
}

/// Errors returned by [`DocumentResolver::resolve`].
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// A candidate file was found on disk but failed to open or parse.
    #[error("failed to open resolved document '{path}': {source}")]
    Open {
        /// Resolved filesystem path that could not be opened.
        path: PathBuf,
        /// Underlying `openswx` error.
        #[source]
        source: openswx::Error,
    },

    /// Multiple distinct candidate files matched a basename fallback search.
    #[error("ambiguous reference '{reference}': matched {} files", matches.len())]
    Ambiguous {
        /// Original reference path stored in the parent document.
        reference: String,
        /// Distinct candidate paths that matched the basename.
        matches: Vec<PathBuf>,
    },
}

/// Abstraction for resolving referenced SolidWorks documents by path.
pub trait DocumentResolver {
    /// Resolves `reference_path` relative to `parent_dir` (`None` for a top-level
    /// entry path, `Some(dir)` for an embedded reference inside a parent document).
    ///
    /// Returns `Ok(None)` when no matching file exists, `Ok(Some(resolved))` on
    /// success, or `Err(ResolveError)` when a candidate is unreadable, corrupt, or
    /// ambiguous.
    ///
    /// # Errors
    /// Returns [`ResolveError`] if a matching file cannot be opened or if basename
    /// fallback finds multiple distinct candidates.
    fn resolve(
        &mut self,
        reference_path: &str,
        parent_dir: Option<&Path>,
    ) -> std::result::Result<Option<ResolvedDocument>, ResolveError>;
}

/// Filesystem-backed [`DocumentResolver`] with prefix substitutions and `Arc` caching.
#[derive(Debug, Default)]
pub struct FileSystemResolver {
    search_dirs: Vec<PathBuf>,
    substitutions: Vec<PathSubstitution>,
    cache: BTreeMap<PathBuf, Arc<Document>>,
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

    fn load_cached(&mut self, path: &Path) -> std::result::Result<ResolvedDocument, ResolveError> {
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(doc) = self.cache.get(&key) {
            return Ok(ResolvedDocument {
                path: key,
                document: Arc::clone(doc),
            });
        }
        let swx = SwxDocument::open(&key).map_err(|source| ResolveError::Open {
            path: key.clone(),
            source,
        })?;
        let doc = Arc::new(swx.into_doc());
        self.cache.insert(key.clone(), Arc::clone(&doc));
        Ok(ResolvedDocument {
            path: key,
            document: doc,
        })
    }

    fn find_candidate(
        &self,
        reference_path: &str,
        parent_dir: Option<&Path>,
    ) -> std::result::Result<Option<PathBuf>, ResolveError> {
        if let Some(dir) = parent_dir {
            self.find_embedded_candidate(reference_path, dir)
        } else {
            self.find_entry_candidate(reference_path)
        }
    }

    fn find_entry_candidate(
        &self,
        reference_path: &str,
    ) -> std::result::Result<Option<PathBuf>, ResolveError> {
        let direct = Path::new(reference_path);
        if direct.is_file() {
            return Ok(Some(direct.to_path_buf()));
        }
        if let Some(found) = apply_substitutions(reference_path, &self.substitutions) {
            return Ok(Some(found));
        }
        let Some(file_name) = extract_filename(reference_path) else {
            return Ok(None);
        };
        find_unique_in_search_dirs(reference_path, file_name, &self.search_dirs)
    }

    fn find_embedded_candidate(
        &self,
        reference_path: &str,
        parent_dir: &Path,
    ) -> std::result::Result<Option<PathBuf>, ResolveError> {
        if let Some(found) = apply_substitutions(reference_path, &self.substitutions) {
            return Ok(Some(found));
        }
        if is_relative_reference(reference_path) {
            let rel = normalize_relative_path(reference_path);
            let joined = parent_dir.join(&rel);
            if joined.is_file() {
                return Ok(Some(joined));
            }
            if let Some(ci) = resolve_case_insensitive(&joined) {
                return Ok(Some(ci));
            }
        } else {
            let direct = Path::new(reference_path);
            if direct.is_file() {
                return Ok(Some(direct.to_path_buf()));
            }
        }
        let Some(file_name) = extract_filename(reference_path) else {
            return Ok(None);
        };
        if let Some(found) = find_in_dir_ci(parent_dir, file_name) {
            return Ok(Some(found));
        }
        find_unique_in_search_dirs(reference_path, file_name, &self.search_dirs)
    }
}

fn is_relative_reference(reference_path: &str) -> bool {
    let trimmed = reference_path.trim();
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let has_drive =
        bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':');
    !has_drive
}

fn normalize_relative_path(reference_path: &str) -> PathBuf {
    let mut rel = PathBuf::new();
    for seg in reference_path.trim().split(['\\', '/']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        rel.push(seg);
    }
    rel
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
        let tail = norm_ref.get(trimmed_prefix.len()..).unwrap_or("");
        if !tail.is_empty() && !tail.starts_with('/') {
            continue;
        }
        let rest = tail.trim_start_matches('/');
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
                let search_root = if current.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    current.as_path()
                };
                let matched = std::fs::read_dir(search_root)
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
    ) -> std::result::Result<Option<ResolvedDocument>, ResolveError> {
        let Some(path) = self.find_candidate(reference_path, parent_dir)? else {
            return Ok(None);
        };
        self.load_cached(&path).map(Some)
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

fn find_unique_in_search_dirs(
    reference_path: &str,
    target_name: &str,
    search_dirs: &[PathBuf],
) -> std::result::Result<Option<PathBuf>, ResolveError> {
    let mut matches = Vec::new();
    for dir in search_dirs {
        collect_in_dir_recursive_ci(dir, target_name, 0, &mut matches);
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for m in matches {
        let canon = std::fs::canonicalize(&m).unwrap_or(m);
        if !unique.contains(&canon) {
            unique.push(canon);
        }
    }
    match unique.len() {
        0 => Ok(None),
        1 => Ok(unique.into_iter().next()),
        _ => Err(ResolveError::Ambiguous {
            reference: reference_path.to_owned(),
            matches: unique,
        }),
    }
}

fn collect_in_dir_recursive_ci(
    dir: &Path,
    target_name: &str,
    depth: usize,
    out: &mut Vec<PathBuf>,
) {
    const MAX_SEARCH_DEPTH: usize = 6;
    if depth > MAX_SEARCH_DEPTH {
        return;
    }
    if let Some(found) = find_in_dir_ci(dir, target_name) {
        out.push(found);
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_in_dir_recursive_ci(&path, target_name, depth.saturating_add(1), out);
        }
    }
}

/// In-memory [`DocumentResolver`] useful for deterministic unit tests.
#[derive(Debug, Default)]
pub struct InMemoryResolver {
    docs: BTreeMap<String, Arc<Document>>,
}

impl InMemoryResolver {
    /// Registers a document by filename or full path (matched case-insensitively).
    pub fn insert(&mut self, path_or_name: impl Into<String>, doc: Document) {
        let raw = path_or_name.into();
        let key = extract_filename(&raw).unwrap_or(&raw).to_ascii_lowercase();
        self.docs.insert(key, Arc::new(doc));
    }
}

impl DocumentResolver for InMemoryResolver {
    fn resolve(
        &mut self,
        reference_path: &str,
        _parent_dir: Option<&Path>,
    ) -> std::result::Result<Option<ResolvedDocument>, ResolveError> {
        let Some(name) = extract_filename(reference_path) else {
            return Ok(None);
        };
        let Some(doc) = self.docs.get(&name.to_ascii_lowercase()) else {
            return Ok(None);
        };
        Ok(Some(ResolvedDocument {
            path: PathBuf::from(reference_path),
            document: Arc::clone(doc),
        }))
    }
}
