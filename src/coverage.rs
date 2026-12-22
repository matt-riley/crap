//! Coverage ingestion: sniff the format, normalise every source into a list of
//! measured points, and attribute those points to functions.

use crate::paths::{self, Bases, Scanned};
use crate::score::{Func, Span};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Where coverage tools put their reports, most common first.
const AUTO_DISCOVERY: &[&str] = &[
    "lcov.info",
    "coverage/lcov.info",
    "target/llvm-cov/lcov.info",
    "cov.lcov",
    "coverage-final.json",
    "coverage/coverage-final.json",
    "cobertura.xml",
    "coverage.xml",
    "coverage.out",
];

/// Look for a report under each root in turn, most specific first, so a scan
/// of another tree finds that tree's report rather than the caller's.
pub fn auto_discover(roots: &[PathBuf]) -> Option<PathBuf> {
    roots.iter().find_map(|root| {
        AUTO_DISCOVERY
            .iter()
            .map(|candidate| root.join(candidate))
            .find(|candidate| candidate.is_file())
    })
}

/// Something a report measured: a line, or for Go a basic block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub line: u32,
    /// 0-based byte column, from formats precise enough to give one.
    pub column: Option<u32>,
    pub hits: u64,
    /// How many statements this stands for.
    pub weight: u32,
}

/// Keyed by position so repeated measurements of one place add up.
type Points = BTreeMap<(u32, Option<u32>), (u64, u32)>;
type Files = Vec<(String, Points)>;

fn add(points: &mut Points, at: (u32, Option<u32>), hits: u64, weight: u32) {
    let entry = points.entry(at).or_insert((0, weight));
    entry.0 = entry.0.saturating_add(hits);
}

/// One report, before its names are matched to anything.
struct Document {
    format: &'static str,
    files: Files,
    /// Directories the report says its names are relative to.
    roots: Vec<String>,
}

pub struct Coverage {
    pub source: String,
    pub format: &'static str,
    entries: Vec<(String, Option<PathBuf>)>,
    points: Vec<Vec<Point>>,
}

impl Coverage {
    pub fn load(path: &Path) -> Result<Self, String> {
        Self::load_all(std::slice::from_ref(&path.to_path_buf()))
    }

    pub fn load_all(paths: &[PathBuf]) -> Result<Self, String> {
        let mut formats = Vec::new();
        // A file named by two reports describes one file; sum its hits. Which
        // file a name means depends on where its report is, so two packages'
        // `src/index.ts` stay apart.
        let mut merged: BTreeMap<(Option<PathBuf>, String), Points> = BTreeMap::new();
        for path in paths {
            let text = fs::read_to_string(path)
                .map_err(|e| format!("cannot read coverage {}: {e}", path.display()))?;
            let document = parse(&text)
                .ok_or_else(|| format!("unrecognised coverage format: {}", path.display()))?;
            formats.push(document.format);
            let bases = Bases::around(path).with_roots(&document.roots);
            for (name, points) in document.files {
                let name = crate::normalize_path(&name);
                let key = match bases.resolve(&name) {
                    Some(real) => (Some(real), String::new()),
                    None => (None, name),
                };
                let entry = merged.entry(key).or_default();
                for (at, (hits, weight)) in points {
                    add(entry, at, hits, weight);
                }
            }
        }

        let labels: Vec<String> = paths.iter().map(|path| display(path)).collect();
        let mut coverage = Coverage {
            source: labels.join("+"),
            format: formats.first().copied().unwrap_or("lcov"),
            entries: Vec::new(),
            points: Vec::new(),
        };
        for ((real, name), points) in merged {
            coverage.entries.push((name, real));
            coverage.points.push(
                points
                    .into_iter()
                    .map(|((line, column), (hits, weight))| Point {
                        line,
                        column,
                        hits,
                        weight,
                    })
                    .collect(),
            );
        }
        Ok(coverage)
    }

    /// What was measured in each scanned file; `None` where the report says
    /// nothing about it.
    pub fn assign(&self, files: &[Scanned]) -> Vec<Option<&[Point]>> {
        paths::assign(&self.entries, files)
            .into_iter()
            .map(|entry| entry.map(|i| self.points[i].as_slice()))
            .collect()
    }
}

/// Percentage of `func`'s own code that ran, leaving out the functions defined
/// inside it. `None` means the report says nothing about this code.
pub fn of_function(points: &[Point], func: &Func) -> Option<f64> {
    let outside_nested = |p: &&Point| !func.nested.iter().any(|nested| contains(nested, p));
    let candidates = || points.iter().filter(outside_nested);
    let own = percentage(candidates().filter(|p| contains(&func.span, p)));
    // A function that shares all its lines (`xs.map(|x| x + 1)`) has only those
    // to go on.
    own.or_else(|| {
        let (start, end) = (func.span.start.0, func.span.end.0);
        percentage(candidates().filter(|p| (start..=end).contains(&p.line)))
    })
}

fn contains(span: &Span, point: &Point) -> bool {
    match point.column {
        Some(column) => {
            let at = (point.line, column);
            span.start < at && at < span.end
        }
        None => (span.own.0..=span.own.1).contains(&point.line),
    }
}

fn percentage<'a>(points: impl Iterator<Item = &'a Point>) -> Option<f64> {
    let (mut total, mut covered) = (0u64, 0u64);
    for point in points {
        let weight = u64::from(point.weight);
        total += weight;
        covered += if point.hits > 0 { weight } else { 0 };
    }
    (total > 0).then(|| covered as f64 / total as f64 * 100.0)
}

fn display(path: &Path) -> String {
    crate::normalize_path(path.to_string_lossy().as_ref())
}

fn parse(text: &str) -> Option<Document> {
    let document = |format, files| Document {
        format,
        files,
        roots: Vec::new(),
    };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if text
        .lines()
        .any(|l| l.starts_with("SF:") || l.starts_with("TN:"))
    {
        return Some(document("lcov", parse_lcov(text)));
    }
    if text.starts_with("mode: ") {
        return Some(document("go coverprofile", parse_go(text)));
    }
    if text.starts_with('{') {
        return parse_istanbul(text).map(|files| document("istanbul", files));
    }
    // Clover and JaCoCo are XML too. Reading them as Cobertura would find
    // nothing and look like an untested codebase.
    if text.starts_with('<') && text.contains("<coverage") && text.contains("<packages") {
        return Some(Document {
            roots: cobertura_sources(text),
            ..document("cobertura", parse_cobertura(text))
        });
    }
    None
}

fn parse_lcov(text: &str) -> Files {
    let mut out = Files::new();

    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix("SF:") {
            out.push((name.trim().to_string(), Points::new()));
        } else if let Some(rest) = line.strip_prefix("DA:")
            && let Some((_, points)) = out.last_mut()
        {
            let mut fields = rest.split(',').map(str::trim);
            if let (Some(line), Some(hits)) = (fields.next(), fields.next())
                && let (Ok(line), Ok(hits)) = (line.parse(), hits.parse())
            {
                add(points, (line, None), hits, 1);
            }
        }
    }
    out
}

/// `path/to/file.go:12.5,14.2 2 1` — one entry per basic block: where it
/// starts and ends, how many statements it holds, and how often it ran.
/// Weighting by statements gives the percentage `go tool cover` reports, and
/// keeping the column keeps `if x {` apart from the block it opens.
fn parse_go(text: &str) -> Files {
    let mut by_file: BTreeMap<String, Points> = BTreeMap::new();
    for line in text.lines() {
        if let Some((path, at, statements, hits)) = go_block(line.trim())
            && statements > 0
        {
            let points = by_file.entry(path.to_string()).or_default();
            add(points, at, hits, statements);
        }
    }
    by_file.into_iter().collect()
}

type GoBlock<'a> = (&'a str, (u32, Option<u32>), u32, u64);

fn go_block(line: &str) -> Option<GoBlock<'_>> {
    let (path, rest) = line.rsplit_once(':')?;
    let mut fields = rest.split_whitespace();
    let (start, _) = fields.next()?.split_once(',')?;
    let (line, column) = start.split_once('.')?;
    let column: u32 = column.parse().ok()?;
    Some((
        path,
        (line.parse().ok()?, Some(column.saturating_sub(1))),
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
    ))
}

fn parse_istanbul(text: &str) -> Option<Files> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    let mut out = Files::new();

    for (path, entry) in object {
        let statements = entry.get("statementMap").and_then(|v| v.as_object())?;
        let counts = entry.get("s").and_then(|v| v.as_object());
        let mut points = Points::new();
        for (id, statement) in statements {
            let Some(line) = statement.pointer("/start/line").and_then(|v| v.as_u64()) else {
                continue;
            };
            let hits = counts
                .and_then(|c| c.get(id))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            add(&mut points, (line as u32, None), hits, 1);
        }
        if !points.is_empty() {
            out.push((path.clone(), points));
        }
    }

    (!out.is_empty()).then_some(out)
}

/// `<source>/abs/project/src</source>`: what the filenames are relative to.
fn cobertura_sources(text: &str) -> Vec<String> {
    text.split("<source>")
        .skip(1)
        .filter_map(|rest| rest.split("</source>").next())
        .map(|source| source.trim().to_string())
        .collect()
}

fn parse_cobertura(text: &str) -> Files {
    let mut out = Files::new();
    // Trailing space: `<class name=…>`, not the `<classes>` around them.
    for chunk in text.split("<class ").skip(1) {
        let chunk = chunk.split("</class>").next().unwrap_or(chunk);
        let Some(filename) = attr(chunk, "filename=\"") else {
            continue;
        };
        let mut points = Points::new();
        for tag in chunk.split("<line ").skip(1) {
            let tag = tag.split('>').next().unwrap_or(tag);
            if let (Some(line), Some(hits)) = (
                attr(tag, "number=\"").and_then(|v| v.parse().ok()),
                attr(tag, "hits=\"").and_then(|v| v.parse().ok()),
            ) {
                add(&mut points, (line, None), hits, 1);
            }
        }
        if !points.is_empty() {
            out.push((filename, points));
        }
    }
    out
}

fn attr(text: &str, prefix: &str) -> Option<String> {
    let start = text.find(prefix)? + prefix.len();
    let end = text[start..].find('"')? + start;
    Some(text[start..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Coverage {
        Coverage::load(Path::new(&format!("tests/fixtures/{name}"))).unwrap()
    }

    /// Coverage of lines 1-10 of a file at `path`, when the report has it.
    fn pct(coverage: &Coverage, path: &str) -> Option<f64> {
        let file = Scanned {
            real: Path::new("/elsewhere").join(path),
            name: path.to_string(),
        };
        percentage(coverage.assign(&[file])[0]?.iter().filter(|p| p.line <= 10))
    }

    /// Every format describes the same fictional file: lines 2,3,4 covered,
    /// lines 6,7 not.
    #[test]
    fn every_format_agrees() {
        for name in [
            "lcov.info",
            "coverage.out",
            "cobertura.xml",
            "coverage-final.json",
        ] {
            assert_eq!(pct(&fixture(name), "src/sample.rs"), Some(60.0), "{name}");
        }
    }

    #[test]
    fn suffix_matching_handles_monorepo_prefixes() {
        let coverage = fixture("lcov-prefixed.info");
        assert_eq!(pct(&coverage, "src/sample.rs"), Some(60.0));
    }

    #[test]
    fn ambiguous_suffixes_are_not_guessed() {
        let coverage = fixture("lcov-ambiguous.info");
        assert_eq!(pct(&coverage, "sample.rs"), None);
        assert!(pct(&coverage, "a/sample.rs").is_some());
    }

    /// The flag is repeatable so a unit and an integration report can be
    /// merged, and both name the same sources. That must merge, not vanish,
    /// including when the two are in different formats.
    #[test]
    fn the_same_file_in_two_reports_merges() {
        for second in ["lcov.info", "cobertura.xml"] {
            let paths = ["lcov.info", second].map(|n| Path::new("tests/fixtures").join(n));
            let coverage = Coverage::load_all(&paths).unwrap();
            assert_eq!(coverage.format, "lcov");
            assert_eq!(pct(&coverage, "src/sample.rs"), Some(60.0), "{second}");
        }
    }

    #[test]
    fn a_byte_order_mark_hides_nothing() {
        for text in [
            "SF:a\nDA:1,1\n",
            "mode: set\na:1.1,2.1 1 1\n",
            r#"{"a":{"statementMap":{"0":{"start":{"line":1}}},"s":{"0":1}}}"#,
            r#"<coverage><packages><class filename="a"><line number="1" hits="1"/></class></packages></coverage>"#,
        ] {
            let document = parse(&format!("\u{feff}{text}")).expect(text);
            assert_eq!(document.files.len(), 1, "{text}");
            assert_eq!(document.files[0].0, "a", "{text}");
        }
    }

    #[test]
    fn hit_counts_saturate_rather_than_overflow() {
        let max = u64::MAX;
        let files = parse_lcov(&format!("SF:a\nDA:1,{max}\nDA:1,{max}\n"));
        assert_eq!(files[0].1[&(1, None)].0, max);
    }

    #[test]
    fn go_blocks_carry_position_and_statement_count() {
        assert_eq!(
            go_block("ex.com/a/b.go:12.5,14.2 3 7"),
            Some(("ex.com/a/b.go", (12, Some(4)), 3, 7))
        );
        assert_eq!(go_block("mode: set"), None);
        assert_eq!(go_block("b.go:12.5,14.2 3"), None);
    }

    #[test]
    fn xml_that_is_not_cobertura_is_not_recognised() {
        let clover = "<?xml version=\"1.0\"?><coverage generated=\"1\"><project/></coverage>";
        assert!(parse(clover).is_none());
        assert!(parse("<?xml version=\"1.0\"?><report name=\"jacoco\"/>").is_none());
    }

    #[test]
    fn cobertura_sources_are_read() {
        let text = "<coverage><sources><source>/a/src</source><source> /b </source></sources><packages/></coverage>";
        assert_eq!(parse(text).unwrap().roots, ["/a/src", "/b"]);
    }
}
