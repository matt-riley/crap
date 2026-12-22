//! Lining up the paths other tools print with the files that were scanned.
//!
//! Coverage reports and diffs name files relative to wherever their tool ran.
//! A name that can be found on disk is matched by identity and nothing else;
//! only a name that cannot be found falls back to comparing path suffixes, and
//! then only when exactly one pairing is possible. Attributing one file's
//! coverage to another is worse than admitting there is none.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A scanned file, as the matcher sees it.
#[derive(Debug, Clone)]
pub struct Scanned {
    /// The canonical path: what the file is, however it was spelled.
    pub real: PathBuf,
    /// Its path from the repository root (or the scan root without one), which
    /// is how reports produced elsewhere are most likely to name it.
    pub name: String,
}

/// Where a relative name in a report might be relative to.
#[derive(Debug, Default, Clone)]
pub struct Bases {
    dirs: Vec<PathBuf>,
    /// Go reports name files by import path; this maps the module back to disk.
    module: Option<(String, PathBuf)>,
}

impl Bases {
    pub fn new(dirs: Vec<PathBuf>) -> Self {
        Self { dirs, module: None }
    }

    /// The directory holding `report` and each one above it, up to the
    /// repository root: `packages/a/coverage/lcov.info` usually names files
    /// relative to `packages/a`.
    pub fn around(report: &Path) -> Self {
        let mut dirs = Vec::new();
        let real = report.canonicalize().unwrap_or_default();
        for dir in real.ancestors().skip(1) {
            dirs.push(dir.to_path_buf());
            if dir.join(".git").exists() {
                break;
            }
        }
        let module = dirs.iter().find_map(|dir| {
            let text = std::fs::read_to_string(dir.join("go.mod")).ok()?;
            Some((go_module(&text)?, dir.clone()))
        });
        Self { dirs, module }
    }

    /// The same places, looking under `roots` first.
    pub fn with_roots(&self, roots: &[String]) -> Self {
        let mut bases = self.clone();
        bases.dirs = roots
            .iter()
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
            .chain(self.dirs.iter().cloned())
            .collect();
        bases
    }

    /// The file `name` refers to, when it exists.
    pub fn resolve(&self, name: &str) -> Option<PathBuf> {
        let in_module = self.module.as_ref().and_then(|(module, dir)| {
            let rest = name.strip_prefix(module.as_str())?.strip_prefix('/')?;
            Some(dir.join(rest))
        });
        // Joining an absolute name yields that name, so those work here too.
        in_module
            .into_iter()
            .chain(self.dirs.iter().map(|dir| dir.join(name)))
            .find(|path| path.is_file())
            .and_then(|path| path.canonicalize().ok())
    }
}

/// `module example.com/thing` out of a `go.mod`.
fn go_module(text: &str) -> Option<String> {
    let rest = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("module "))?;
    let name = rest.split("//").next()?.trim().trim_matches('"');
    (!name.is_empty()).then(|| name.to_string())
}

/// For each scanned file, the index of the entry describing it.
///
/// An entry is the name a report used and the file that name resolved to.
pub fn assign(entries: &[(String, Option<PathBuf>)], files: &[Scanned]) -> Vec<Option<usize>> {
    let mut exact: HashMap<&Path, usize> = HashMap::new();
    let mut loose = Suffixes::default();
    for (i, (name, real)) in entries.iter().enumerate() {
        match real {
            Some(real) => {
                exact.insert(real, i);
            }
            None => loose.add(name, i),
        }
    }

    let mut claims: HashMap<usize, Vec<(usize, bool)>> = HashMap::new();
    let mut out = vec![None; files.len()];
    for (file, scanned) in files.iter().enumerate() {
        if let Some(entry) = exact.get(scanned.real.as_path()) {
            out[file] = Some(*entry);
        } else if let Some((entry, same_name)) = loose.find(&scanned.name) {
            claims.entry(entry).or_default().push((file, same_name));
        }
    }
    // Two packages' `src/index.ts` cannot both be the one the report means,
    // unless one of them is spelled exactly that way from the root.
    for (entry, claimants) in claims {
        let named: Vec<_> = claimants.iter().filter(|(_, same)| *same).collect();
        match (named.as_slice(), claimants.as_slice()) {
            ([(file, _)], _) | ([], [(file, _)]) => out[*file] = Some(entry),
            _ => {}
        }
    }
    out
}

/// Names indexed by every trailing run of path components.
#[derive(Default)]
struct Suffixes {
    full: HashMap<String, usize>,
    by_suffix: HashMap<String, Vec<usize>>,
}

impl Suffixes {
    fn add(&mut self, name: &str, entry: usize) {
        for (i, suffix) in suffixes(name).into_iter().enumerate() {
            if i == 0 {
                self.full.insert(suffix.clone(), entry);
            }
            self.by_suffix.entry(suffix).or_default().push(entry);
        }
    }

    /// The one entry whose name ends with `name` or that `name` ends with, and
    /// whether the two are the same.
    fn find(&self, name: &str) -> Option<(usize, bool)> {
        let keys = suffixes(name);
        let whole = keys.first()?;
        if let Some(entry) = self.full.get(whole) {
            return Some((*entry, true));
        }
        match self.by_suffix.get(whole).map(Vec::as_slice) {
            Some([entry]) => Some((*entry, false)),
            Some(_) => None,
            None => keys
                .iter()
                .find_map(|key| self.full.get(key))
                .map(|entry| (*entry, false)),
        }
    }
}

/// `a/b/c.rs` -> `["a/b/c.rs", "b/c.rs", "c.rs"]`
fn suffixes(path: &str) -> Vec<String> {
    let path = crate::normalize_path(path);
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    (0..parts.len()).map(|i| parts[i..].join("/")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scanned(names: &[&str]) -> Vec<Scanned> {
        names
            .iter()
            .map(|name| Scanned {
                real: Path::new("/repo").join(name),
                name: name.to_string(),
            })
            .collect()
    }

    /// Entries that resolved to nothing on disk.
    fn assign_loose(entries: &[&str], files: &[&str]) -> Vec<Option<usize>> {
        let entries: Vec<_> = entries.iter().map(|e| (e.to_string(), None)).collect();
        assign(&entries, &scanned(files))
    }

    #[test]
    fn suffixes_are_longest_first() {
        assert_eq!(suffixes("./src/a/b.ts"), ["src/a/b.ts", "a/b.ts", "b.ts"]);
    }

    #[test]
    fn a_name_from_another_root_matches_in_either_direction() {
        assert_eq!(assign_loose(&["/ci/src/a.rs"], &["src/a.rs"]), [Some(0)]);
        assert_eq!(assign_loose(&["src/a.rs"], &["pkg/src/a.rs"]), [Some(0)]);
        // `a.rs` is a substring of `data.rs`, not a suffix of its path.
        assert_eq!(assign_loose(&["data.rs"], &["a.rs"]), [None]);
    }

    #[test]
    fn a_shared_basename_is_not_a_match() {
        assert_eq!(assign_loose(&["b/index.ts"], &["a/index.ts"]), [None]);
    }

    #[test]
    fn ambiguity_on_either_side_is_not_guessed_at() {
        assert_eq!(assign_loose(&["x/a.rs", "y/a.rs"], &["a.rs"]), [None]);
        assert_eq!(
            assign_loose(&["src/i.ts"], &["a/src/i.ts", "b/src/i.ts"]),
            [None, None]
        );
        // but a file spelled exactly like the entry is not ambiguous
        assert_eq!(
            assign_loose(&["src/i.ts"], &["a/src/i.ts", "src/i.ts"]),
            [None, Some(0)]
        );
    }

    /// An entry known to be some other file must never be borrowed by suffix.
    #[test]
    fn a_resolved_entry_matches_only_itself() {
        let entries = [("src/a.rs".to_string(), Some("/repo/x/src/a.rs".into()))];
        assert_eq!(
            assign(&entries, &scanned(&["src/a.rs", "x/src/a.rs"])),
            [None, Some(0)]
        );
    }

    #[test]
    fn go_module_lines_parse() {
        assert_eq!(
            go_module("// hi\nmodule ex.com/a // why\n\ngo 1.24\n").as_deref(),
            Some("ex.com/a")
        );
        assert_eq!(go_module("go 1.24\n"), None);
    }
}
