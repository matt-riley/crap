//! Changed-line detection for feature work: score only the functions a branch
//! touched, so a diff against `main` answers "is *my* code risky?".
//!
//! A function is considered changed when a line added by the diff falls inside
//! it, or when lines were deleted from between two of the lines it still has.

use crate::paths::{self, Bases, Scanned};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Every line, for files that are new in their entirety.
const WHOLE_FILE: (u32, u32) = (1, u32::MAX);

#[derive(Debug, Default, Clone)]
pub struct Changed {
    ranges: HashMap<String, Vec<(u32, u32)>>,
    /// Where the diff's names start from.
    root: Root,
    pub files: usize,
    pub hunks: usize,
}

#[derive(Debug, Default, Clone)]
enum Root {
    /// Nobody said; go by the names alone.
    #[default]
    Unknown,
    /// Probably one of these.
    Likely(Bases),
    /// Exactly here, because git produced the diff.
    Known(PathBuf),
}

impl Changed {
    /// Diff the working tree against `rev` using git, including untracked files
    /// — new files are the most likely thing to be written during feature work
    /// and `git diff` alone does not show them.
    pub fn from_git(rev: &str, dir: &Path) -> Result<Self, String> {
        let root = toplevel(dir).unwrap_or_else(|| dir.to_path_buf());
        let output = git(
            // Spell out everything the user's config could change about the
            // output: paths relative to the root, unquoted, under a/ and b/.
            // Ending the options keeps a rev that opens with `-` from being
            // read as one (`--diff=--output=…` writes files otherwise).
            &[
                "-c",
                "core.quotePath=false",
                "-c",
                "diff.relative=false",
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--unified=0",
                "--end-of-options",
                rev,
            ],
            &format!("diff {rev}"),
            &root,
        )?;
        let mut changed = Self::parse(&String::from_utf8_lossy(&output.stdout));
        // A range compares two commits, and an untracked file is in neither.
        if !rev.contains("..") {
            changed.add_untracked(&root)?;
        }
        changed.root = Root::Known(root);
        Ok(changed)
    }

    /// Read names in the diff as relative to one of `dirs`, where they exist.
    pub fn relative_to(mut self, dirs: Vec<PathBuf>) -> Self {
        self.root = Root::Likely(Bases::new(dirs));
        self
    }

    /// Ask git which files it is not tracking yet and count them as new.
    fn add_untracked(&mut self, root: &Path) -> Result<(), String> {
        let output = git(
            &["ls-files", "--others", "--exclude-standard", "-z"],
            "ls-files",
            root,
        )?;
        for raw in output.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            let path = crate::normalize_path(&String::from_utf8_lossy(raw));
            if self.ranges.insert(path, vec![WHOLE_FILE]).is_none() {
                self.files += 1;
            }
        }
        Ok(())
    }

    /// Parse a unified diff in the format `git diff` produces.
    pub fn parse(text: &str) -> Self {
        let mut changed = Self::default();
        let mut old = "";
        let mut current: Option<String> = None;
        let mut hunk = Hunk::default();

        for raw in text.lines() {
            // Inside a hunk only the counts in its header say where it ends:
            // deleting the Lua comment `-- x` prints as `--- x`.
            if hunk.is_open() && hunk.take(raw) {
                continue;
            }
            changed.close(&mut hunk, &current);
            if let Some(next) = Hunk::parse(raw) {
                hunk = next;
                changed.hunks += 1;
            } else if let Some(rest) = raw.strip_prefix("--- ") {
                old = rest;
            } else if let Some(rest) = raw.strip_prefix("+++ ") {
                current = new_path(rest, old);
                changed.files += usize::from(current.is_some());
            }
        }
        changed.close(&mut hunk, &current);
        changed
    }

    fn close(&mut self, hunk: &mut Hunk, current: &Option<String>) {
        let touched = std::mem::take(hunk).touched;
        if let Some(path) = current
            && !touched.is_empty()
        {
            self.ranges.entry(path.clone()).or_default().extend(touched);
        }
    }

    /// Touched ranges for each scanned file; `None` where the diff does not
    /// touch it.
    pub fn assign(&self, files: &[Scanned]) -> Vec<Option<&[(u32, u32)]>> {
        let (names, ranges): (Vec<_>, Vec<_>) = self
            .ranges
            .iter()
            .map(|(name, ranges)| ((name.clone(), self.locate(name)), ranges.as_slice()))
            .unzip();
        paths::assign(&names, files)
            .into_iter()
            .map(|entry| entry.map(|i| ranges[i]))
            .collect()
    }

    fn locate(&self, name: &str) -> Option<PathBuf> {
        match &self.root {
            Root::Unknown => None,
            Root::Likely(bases) => bases.resolve(name),
            Root::Known(root) => {
                let path = root.join(name);
                Some(path.canonicalize().unwrap_or(path))
            }
        }
    }
}

/// The body of one `@@` section.
#[derive(Default)]
struct Hunk {
    /// Lines the header promised that have not been seen yet.
    old_left: u32,
    new_left: u32,
    /// Next line number in the new file.
    line: u32,
    /// Lines added, and gaps left by deletions: a gap in front of line `n` is
    /// `(n, n - 1)`, which overlaps exactly the functions on both sides of it.
    touched: Vec<(u32, u32)>,
}

impl Hunk {
    /// `@@ -1,3 +4,7 @@`; a missing count means one line.
    fn parse(header: &str) -> Option<Self> {
        let mut fields = header.strip_prefix("@@ -")?.split_whitespace();
        let (_, old_left) = span(fields.next()?)?;
        let (line, new_left) = span(fields.next()?.strip_prefix('+')?)?;
        Some(Self {
            old_left,
            new_left,
            // With nothing on the new side the header names the line before.
            line: line + u32::from(new_left == 0),
            touched: Vec::new(),
        })
    }

    fn is_open(&self) -> bool {
        self.old_left > 0 || self.new_left > 0
    }

    /// Consume one line, or refuse it as not being part of a hunk at all.
    fn take(&mut self, raw: &str) -> bool {
        match raw.as_bytes().first() {
            Some(b'+') => {
                match self.touched.last_mut() {
                    Some((_, end)) if *end + 1 == self.line => *end = self.line,
                    _ => self.touched.push((self.line, self.line)),
                }
                self.line += 1;
                self.new_left = self.new_left.saturating_sub(1);
            }
            Some(b'-') => {
                // Right after an addition the gap says nothing new.
                if self
                    .touched
                    .last()
                    .is_none_or(|(_, end)| end + 1 != self.line)
                {
                    self.touched.push((self.line, self.line.saturating_sub(1)));
                }
                self.old_left = self.old_left.saturating_sub(1);
            }
            // "\\ No newline at end of file"
            Some(b'\\') => {}
            // Context. Some tools strip the space off a blank one.
            Some(b' ') | None => {
                self.line += 1;
                self.old_left = self.old_left.saturating_sub(1);
                self.new_left = self.new_left.saturating_sub(1);
            }
            _ => return false,
        }
        true
    }
}

/// `4,7` -> (4, 7); `4` -> (4, 1)
fn span(text: &str) -> Option<(u32, u32)> {
    let (start, count) = text.split_once(',').unwrap_or((text, "1"));
    Some((start.parse().ok()?, count.parse().ok()?))
}

/// `what` stands in for the arguments in an error message.
fn git(args: &[&str], what: &str, dir: &Path) -> Result<std::process::Output, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        // Git answers some failures with its entire usage text. Quote one line
        // and no more, or a mistyped rev floods the caller's context window.
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("failed");
        let hint = if stderr.to_lowercase().contains("not a git repository") {
            " (use --diff-file, or run inside a repository)"
        } else {
            ""
        };
        return Err(format!(
            "git {} failed: {}{hint}",
            truncate(what, 80),
            truncate(first, 200)
        ));
    }
    Ok(output)
}

/// Repo root of `dir`, when git can name one. Used to anchor coverage
/// auto-discovery to the tree being scanned.
pub fn toplevel(dir: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let path = PathBuf::from(text.trim());
    (!path.as_os_str().is_empty()).then_some(path)
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let cut = (0..max)
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    format!("{}…", &text[..cut])
}

/// Whether any range reaches into the function on lines `start..=end`.
pub fn overlaps(ranges: &[(u32, u32)], start: u32, end: u32) -> bool {
    ranges
        .iter()
        .any(|(low, high)| *low <= end && start <= *high)
}

/// `+++ b/src/foo.ts` -> `src/foo.ts`; `/dev/null` for a deletion. `old` is
/// what the `---` line said.
fn new_path(rest: &str, old: &str) -> Option<String> {
    let clean = |text: &str| unquote(text.split('\t').next().unwrap_or(text).trim());
    let path = clean(rest);
    if path == "/dev/null" {
        return None;
    }
    // Prefixes tell the two sides apart, so identical sides have none and
    // `a/` is a real directory (`diff.noprefix`).
    if path == clean(old) {
        return Some(crate::normalize_path(&path));
    }
    Some(crate::normalize_path(strip_prefix(&path)))
}

/// Git quotes names holding quotes, control characters or (by default)
/// anything outside ASCII, C-style: `"b/caf\303\251.rs"`.
fn unquote(path: &str) -> String {
    let Some(inner) = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')) else {
        return path.to_string();
    };
    let mut out = Vec::new();
    let mut rest = inner.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        if *first != b'\\' {
            out.push(*first);
            continue;
        }
        let octal = tail
            .iter()
            .take(3)
            .take_while(|b| (b'0'..=b'7').contains(b));
        let digits = octal.count();
        if digits > 0 {
            let value = tail[..digits]
                .iter()
                .fold(0u32, |value, digit| value * 8 + u32::from(digit - b'0'));
            out.push(value as u8);
            rest = &tail[digits..];
        } else if let [escape, tail @ ..] = tail {
            out.push(match escape {
                b'n' => b'\n',
                b't' => b'\t',
                other => *other,
            });
            rest = tail;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Diff prefixes: `a/` and `b/` by default, `i/`, `w/`, `c/` and `o/` under
/// `diff.mnemonicPrefix`.
fn strip_prefix(path: &str) -> &str {
    match path.as_bytes() {
        [b'a' | b'b' | b'c' | b'w' | b'i' | b'o', b'/', ..] => &path[2..],
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Changed {
        /// Ranges for one file, matched by name alone.
        fn ranges_for(&self, path: &str) -> Option<Vec<(u32, u32)>> {
            let file = Scanned {
                real: Path::new("/elsewhere").join(path),
                name: path.to_string(),
            };
            self.assign(&[file])[0].map(<[_]>::to_vec)
        }
    }

    const DIFF: &str = "\
diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,4 @@
 keep
+added at two
 keep
 keep
@@ -10,2 +11,2 @@
 keep
-old
+added at twelve
diff --git a/src/gone.rs b/src/gone.rs
deleted file mode 100644
--- a/src/gone.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-a
-b
diff --git a/src/new.rs b/src/new.rs
new file mode 100644
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,3 @@
+one
+two
+three
";

    #[test]
    fn added_lines_become_ranges() {
        let changed = Changed::parse(DIFF);
        assert_eq!(changed.files, 2, "the deletion must not claim a file");
        // two hunks in a.rs, the deleted file, and the new file
        assert_eq!(changed.hunks, 4);
        assert_eq!(
            changed.ranges_for("src/a.rs").unwrap(),
            vec![(2, 2), (12, 12)]
        );
        assert_eq!(changed.ranges_for("src/new.rs").unwrap(), vec![(1, 3)]);
    }

    #[test]
    fn deleted_files_are_not_reported() {
        assert!(Changed::parse(DIFF).ranges_for("src/gone.rs").is_none());
    }

    #[test]
    fn containment_is_inclusive_at_both_ends() {
        let changed = Changed::parse(DIFF);
        let ranges = changed.ranges_for("src/a.rs").unwrap();
        assert!(!overlaps(&ranges, 1, 1));
        assert!(overlaps(&ranges, 1, 2));
        assert!(overlaps(&ranges, 12, 12));
        assert!(overlaps(&ranges, 2, 11));
        assert!(!overlaps(&ranges, 13, 20));
    }

    #[test]
    fn a_path_from_another_root_still_matches() {
        let changed = Changed::parse(DIFF);
        assert!(changed.ranges_for("app/src/a.rs").is_some());
    }

    #[test]
    fn adjacent_additions_become_one_range() {
        let changed = Changed::parse("--- a/x.ts\n+++ b/x.ts\n@@ -0,0 +1,4 @@\n+a\n+b\n+c\n+d\n");
        assert_eq!(changed.ranges_for("x.ts").unwrap(), vec![(1, 4)]);
    }

    #[test]
    fn context_lines_split_runs() {
        let changed = Changed::parse("+++ b/x.ts\n@@ -1,3 +1,3 @@\n+a\n ctx\n+b\n");
        assert_eq!(changed.ranges_for("x.ts").unwrap(), vec![(1, 1), (3, 3)]);
    }

    #[test]
    fn plain_untabbed_diff_paths_work() {
        let changed = Changed::parse("+++ src/x.ts\t2024-01-01 00:00:00\n@@ -0,0 +1 @@\n+a\n");
        assert_eq!(changed.ranges_for("src/x.ts").unwrap(), vec![(1, 1)]);
    }

    /// `git diff --relative` uses c/ and w/ instead of a/ and b/.
    #[test]
    fn relative_style_prefixes_are_stripped() {
        let changed = Changed::parse("--- c/src/x.ts\n+++ w/src/x.ts\n@@ -1,0 +2 @@\n+a\n");
        assert_eq!(changed.ranges_for("src/x.ts").unwrap(), vec![(2, 2)]);
    }

    /// `a.rs` is a substring of `data.rs`; only a path boundary makes it the
    /// same file.
    #[test]
    fn suffix_matches_need_a_path_boundary() {
        let changed = Changed::parse("+++ b/data.rs\n@@ -2,0 +3 @@\n+x\n");
        assert!(changed.ranges_for("data.rs").is_some());
        assert!(changed.ranges_for("a.rs").is_none());
        // the legitimate cross-root case still works
        assert!(changed.ranges_for("app/data.rs").is_some());
    }

    /// A rev that opens like an option must fail rather than let git act on it.
    #[test]
    fn a_rev_that_opens_like_an_option_is_not_one() {
        let injected = std::env::temp_dir().join("crap-injected-rev.txt");
        let _ = std::fs::remove_file(&injected);
        let rev = format!("--output={}", injected.display());
        assert!(
            Changed::from_git(&rev, Path::new(".")).is_err(),
            "git accepted {rev:?} as a revision"
        );
        assert!(!injected.exists(), "git wrote to the path named by the rev");
    }

    /// Deleting `-- x` prints `--- x` and adding `++ y` prints `+++ y`.
    #[test]
    fn hunk_bodies_that_look_like_headers_are_still_bodies() {
        let changed = Changed::parse(
            "--- a/x.lua\n+++ b/x.lua\n@@ -2,2 +2,2 @@\n--- old comment\n-b\n+++ c\n+d\n",
        );
        assert_eq!(changed.files, 1);
        assert_eq!(changed.ranges_for("x.lua").unwrap(), vec![(2, 3)]);
    }

    /// Lines gone from inside a function touch it; a neighbour that vanished
    /// whole does not touch what is left on either side.
    #[test]
    fn a_deletion_touches_only_what_surrounds_it() {
        // Lines 1-3 and 4-6 are functions; what was between or in them went.
        for (hunk, first, second) in [
            ("@@ -3,2 +2,0 @@\n-x\n-y\n", true, false),
            ("@@ -4,2 +3,0 @@\n-x\n-y\n", false, false),
            ("@@ -5 +4,0 @@\n-x\n", false, true),
            ("@@ -1,4 +1,3 @@\n a\n-x\n b\n c\n", true, false),
            ("@@ -1,2 +0,0 @@\n-x\n-y\n", false, false),
        ] {
            let changed = Changed::parse(&format!("--- a/x.rs\n+++ b/x.rs\n{hunk}"));
            let ranges = changed.ranges_for("x.rs").unwrap();
            assert_eq!(overlaps(&ranges, 1, 3), first, "{hunk}");
            assert_eq!(overlaps(&ranges, 4, 6), second, "{hunk}");
        }
    }

    #[test]
    fn a_diff_without_prefixes_keeps_a_directory_called_a() {
        let changed = Changed::parse("--- a/x.ts\n+++ a/x.ts\n@@ -1 +1 @@\n-a\n+b\n");
        assert!(changed.ranges_for("a/x.ts").is_some());
        assert!(changed.ranges.contains_key("a/x.ts"));
    }

    #[test]
    fn quoted_paths_are_decoded() {
        assert_eq!(unquote(r#""b/caf\303\251.rs""#), "b/café.rs");
        assert_eq!(unquote(r#""b/a\"\t\\b.rs""#), "b/a\"\t\\b.rs");
        assert_eq!(unquote("b/plain.rs"), "b/plain.rs");
    }

    #[test]
    fn hunk_headers_without_counts_parse() {
        let parts = |header| Hunk::parse(header).map(|h| (h.old_left, h.line, h.new_left));
        assert_eq!(parts("@@ -1 +4 @@"), Some((1, 4, 1)));
        assert_eq!(parts("@@ -1,3 +4,7 @@ fn x()"), Some((3, 4, 7)));
        assert_eq!(parts("garbage"), None);
    }
}
