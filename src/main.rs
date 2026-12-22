use clap::{Parser, ValueEnum};
use crap_cli::baseline::Baseline;
use crap_cli::coverage::{self, Coverage};
use crap_cli::diff::{self, Changed};
use crap_cli::lang::Lang;
use crap_cli::paths::Scanned;
use crap_cli::report::{CovInfo, DiffInfo, Dropped, Finding, Report, Summary};
use crap_cli::score::{self, Options};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tree_sitter::Parser as TreeSitter;

const AFTER_HELP: &str = "\
CRAP(m) = comp(m)^2 * (1 - cov(m)/100)^3 + comp(m)

comp is cyclomatic complexity (1 + branch sites). cov is the share of
instrumented lines covered inside the function. With no coverage report every
function is scored at 0% coverage, so every score is the cc^2 + cc upper bound.

Exit codes: 0 report, 1 --fail-above tripped or --fail-on-regression found
one, 2 error.

Feature work: --diff scores only the functions a branch touched. `--diff`
covers uncommitted work, `--diff main` adds it to the difference from main,
and `--diff 'main...HEAD'` is the committed work since branching. --diff-file
reads a patch instead, so CI can pass one in.";

#[derive(Parser)]
#[command(
    name = "crap",
    version,
    about = "Rank functions by Change Risk Anti-Patterns score",
    after_help = AFTER_HELP
)]
struct Cli {
    /// Files or directories to scan
    #[arg(value_name = "PATH", default_value = ".")]
    paths: Vec<PathBuf>,

    /// Coverage report; format detected from content. Repeatable.
    #[arg(short, long, value_name = "FILE")]
    coverage: Vec<PathBuf>,

    /// Ignore auto-discovered coverage and score everything at 0%
    #[arg(long)]
    no_coverage: bool,

    /// Diff the working tree against REV and score only changed functions
    #[arg(
        long,
        value_name = "REV",
        num_args = 0..=1,
        default_missing_value = "HEAD",
        conflicts_with = "diff_file"
    )]
    diff: Option<String>,

    /// Score only functions touched by a unified diff file (use - for stdin)
    #[arg(long, value_name = "PATH")]
    diff_file: Option<PathBuf>,

    /// CRAP score above which a function is reported
    #[arg(long, default_value_t = 30.0, value_name = "N", value_parser = positive)]
    threshold: f64,

    /// Maximum findings to report
    #[arg(long, default_value_t = 20, value_name = "N")]
    top: usize,

    /// Approximate token budget for JSON output (chars/4); 0 disables it
    #[arg(long, default_value_t = 1500, value_name = "N")]
    max_tokens: usize,

    /// Include functions at or below the threshold
    #[arg(long)]
    all: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Json)]
    format: Format,

    /// Include a one-line signature excerpt per finding
    #[arg(long)]
    snippet: bool,

    /// Score test files, #[cfg(test)] modules and #[test] functions too
    #[arg(long)]
    include_tests: bool,

    /// Additional gitignore-style pattern to skip. Repeatable.
    #[arg(long, value_name = "GLOB")]
    exclude: Vec<String>,

    /// Exit 1 when any function exceeds the threshold
    #[arg(long)]
    fail_above: bool,

    /// Compare against an earlier JSON report: new or worse offenders are marked
    #[arg(long, value_name = "FILE")]
    baseline: Option<PathBuf>,

    /// Exit 1 when an offender is new or worse than in --baseline
    #[arg(long, requires = "baseline")]
    fail_on_regression: bool,

    /// Print nothing (useful with --fail-above)
    #[arg(short, long)]
    quiet: bool,
}

/// A threshold of zero would divide the crap load by it.
fn positive(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(value) if value > 0.0 && value.is_finite() => Ok(value),
        _ => Err("must be a number above 0".to_string()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    Json,
    Text,
    Summary,
    Github,
}

/// Never scanned: build output and dependencies.
const ALWAYS_SKIP: &[&str] = &[
    "node_modules/",
    "target/",
    "dist/",
    "build/",
    "out/",
    "vendor/",
    "coverage/",
    "__pycache__/",
];

/// Skipped unless --include-tests: test code is complex by nature and is not
/// what anyone means by "risky untested logic".
const TEST_SKIP: &[&str] = &[
    "tests/",
    "test/",
    "__tests__/",
    "spec/",
    "testdata/",
    "*.test.*",
    "*.spec.*",
    "*_test.go",
    "*_test.lua",
    "*_spec.lua",
    // `#[cfg(test)] mod tests;` keeps the attribute in another file.
    "tests.rs",
    "*_tests.rs",
];

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("crap: {message}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: &Cli) -> Result<ExitCode, String> {
    let repo = diff::toplevel(scan_dir(cli));
    let coverage = load_coverage(cli, repo.as_deref())?;
    let baseline = cli.baseline.as_deref().map(Baseline::load).transpose()?;
    let changed = load_diff(cli, repo.as_deref())?;
    if changed.is_none() && baseline.as_ref().is_some_and(|b| b.diff_filtered) {
        return Err(
            "a full scan needs a complete baseline; regenerate without --diff or --diff-file"
                .into(),
        );
    }
    let (files, unwalkable) = collect(cli, repo.as_deref())?;
    if files.is_empty() {
        // Nothing scanned is not the same as nothing wrong.
        eprintln!("crap: warning: no source files to score (see Skips in the README)");
    }

    let parsed: Vec<Parsed> = files
        .par_iter()
        .map_init(TreeSitter::new, |parser, file| {
            parse_file(parser, file, cli)
        })
        .collect();

    let scanned: Vec<Scanned> = files.into_iter().map(|file| file.scanned).collect();
    let covered = coverage.as_ref().map(|c| c.assign(&scanned));
    let touched = changed.as_ref().map(|c| c.assign(&scanned));
    let mut scored = score_all(&parsed, covered.as_deref(), cli.threshold);
    if let Some(baseline) = &baseline {
        compare(&mut scored, baseline);
    }
    let total_functions = scored.len();
    if let Some(touched) = &touched {
        keep_touched(&mut scored, &parsed, touched);
    }

    let mut summary = summarize(&scored, &parsed, total_functions, cli.threshold);
    summary.unreadable += unwalkable;
    scored.sort_by(|a, b| {
        b.crap
            .total_cmp(&a.crap)
            .then(b.cc.cmp(&a.cc))
            .then(a.file.cmp(&b.file))
            .then(a.line.cmp(&b.line))
    });

    let shown = if cli.all {
        scored.len()
    } else {
        summary.offenders
    };
    let report = Report {
        ok: summary.offenders == 0,
        coverage: coverage.as_ref().map(|c| CovInfo {
            source: c.source.clone(),
            format: c.format,
            files_matched: matched(&covered),
        }),
        diff: changed.as_ref().map(|c| DiffInfo {
            source: diff_source(cli),
            files: c.files,
            matched_files: matched(&touched),
            functions: scored.len(),
        }),
        summary,
        findings: &scored[..shown],
        dropped: Dropped {
            below_threshold: scored.len() - shown,
            unchanged: total_functions - scored.len(),
            ..Dropped::default()
        },
    };

    if !cli.quiet {
        print(&match cli.format {
            Format::Json => report.render_json(cli.max_tokens, cli.top) + "\n",
            Format::Github => report.render_github(cli.top),
            Format::Summary => report.render_json(0, 0) + "\n",
            Format::Text => report.render_text(cli.top),
        })?;
    }

    if (cli.fail_above && !report.ok) || (cli.fail_on_regression && report.summary.regressed > 0) {
        return Ok(ExitCode::from(1));
    }
    Ok(ExitCode::SUCCESS)
}

/// Write the report. A reader that stopped early (`crap … | head`) has what it
/// wanted, and the exit code still has to carry the verdict.
fn print(text: &str) -> Result<(), String> {
    use std::io::{ErrorKind, Write};
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(format!("cannot write report: {e}")),
        _ => Ok(()),
    }
}

/// How many scanned files a report or diff had something to say about.
fn matched<T>(assigned: &Option<Vec<Option<T>>>) -> usize {
    assigned.iter().flatten().flatten().count()
}

struct File {
    path: PathBuf,
    scanned: Scanned,
    display: String,
    lang: Lang,
}

struct Parsed {
    path: String,
    funcs: Vec<score::Func>,
    /// tree-sitter hit ERROR or MISSING nodes; findings here are partial.
    unparsed: bool,
    /// The file could not be read at all, so it contributed nothing.
    unreadable: bool,
}

fn parse_file(parser: &mut TreeSitter, file: &File, cli: &Cli) -> Parsed {
    let empty = |path: &str| Parsed {
        path: path.to_string(),
        funcs: Vec::new(),
        unparsed: false,
        unreadable: false,
    };
    let Ok(source) = std::fs::read(&file.path) else {
        return Parsed {
            unreadable: true,
            ..empty(&file.display)
        };
    };
    if parser.set_language(&file.lang.grammar()).is_err() {
        return empty(&file.display);
    }
    let Some(tree) = parser.parse(&source, None) else {
        return empty(&file.display);
    };
    let options = Options {
        include_tests: cli.include_tests,
        snippet: cli.snippet,
    };
    let funcs = score::discover(&tree, &source, file.lang, options);
    Parsed {
        path: file.display.clone(),
        funcs,
        unparsed: tree.root_node().has_error(),
        unreadable: false,
    }
}

/// Every function in the scan, in the order it was parsed.
fn score_all(
    parsed: &[Parsed],
    covered: Option<&[Option<&[coverage::Point]>]>,
    threshold: f64,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for (i, file) in parsed.iter().enumerate() {
        let points = covered.and_then(|c| c[i]);
        for func in &file.funcs {
            let cov = points.and_then(|p| coverage::of_function(p, func));
            // Judge the number that gets printed, so a function shown as 30.0
            // is never reported as over a threshold of 30.
            let crap = round1(score::crap(func.cc, cov));
            out.push(Finding {
                file: file.path.clone(),
                line: func.line,
                name: func.name.clone(),
                scope: func.scope.clone(),
                sig: func.sig.clone(),
                cc: func.cc,
                cov: cov.map(round1),
                crap,
                before: None,
                regressed: false,
                sev: score::severity(crap, threshold),
            });
        }
    }
    out
}

/// Drop every finding the diff did not reach. `scored` is still in the order
/// `score_all` produced it.
fn keep_touched(scored: &mut Vec<Finding>, parsed: &[Parsed], touched: &[Option<&[(u32, u32)]>]) {
    let mut keep = parsed.iter().zip(touched).flat_map(|(file, ranges)| {
        file.funcs
            .iter()
            .map(move |f| ranges.is_some_and(|r| diff::overlaps(r, f.line, f.end_line)))
    });
    scored.retain(|_| keep.next().unwrap_or(false));
}

/// Mark what is new or worse. Only offenders can regress, so a baseline
/// captured without `--all` still works: absent there means newly over the
/// line.
fn compare(scored: &mut [Finding], baseline: &Baseline) {
    let functions: Vec<_> = scored
        .iter()
        .map(|f| (f.file.as_str(), f.scope.as_deref(), f.name.as_str(), f.crap))
        .collect();
    let before = baseline.before(&functions);
    for (finding, before) in scored.iter_mut().zip(before) {
        finding.before = before.map(round1);
        finding.regressed =
            finding.sev != "ok" && finding.before.is_none_or(|before| finding.crap > before);
    }
}

/// `scored` is the set the report describes — every function normally, only the
/// changed ones in diff mode. `functions` stays the size of the whole scan so
/// the summary never quietly changes meaning between modes.
fn summarize(scored: &[Finding], parsed: &[Parsed], functions: usize, threshold: f64) -> Summary {
    let offenders = scored.iter().filter(|f| f.crap > threshold);
    let load: f64 = offenders
        .clone()
        .map(|f| score::crap_load(f.cc, f.cov, threshold))
        .sum();
    let worst = scored.iter().map(|f| f.crap).fold(0.0, f64::max);
    let mean = if scored.is_empty() {
        0.0
    } else {
        scored.iter().map(|f| f.crap).sum::<f64>() / scored.len() as f64
    };
    Summary {
        files: parsed.len(),
        functions,
        offenders: offenders.count(),
        worst: round1(worst),
        mean: round1(mean),
        crap_load: load.ceil() as u32,
        threshold,
        unreadable: parsed.iter().filter(|f| f.unreadable).count(),
        unparsed: parsed.iter().filter(|f| f.unparsed).count(),
        regressed: scored.iter().filter(|f| f.regressed).count(),
    }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// The patch to score against, from git or from a file. `None` means score
/// everything.
fn load_diff(cli: &Cli, repo: Option<&Path>) -> Result<Option<Changed>, String> {
    if let Some(path) = &cli.diff_file {
        let text = if path.as_os_str() == "-" {
            let mut buffer = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                .map_err(|e| format!("cannot read diff from stdin: {e}"))?;
            buffer
        } else {
            std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read diff {}: {e}", path.display()))?
        };
        let roots = repo.into_iter().chain([scan_dir(cli), Path::new(".")]);
        let roots = roots.map(Path::to_path_buf).collect();
        return Ok(Some(Changed::parse(&text).relative_to(roots)));
    }
    match &cli.diff {
        Some(rev) => Changed::from_git(rev, scan_dir(cli)).map(Some),
        None => Ok(None),
    }
}

/// Anchor both Git and coverage discovery at the first scan path.
fn scan_dir(cli: &Cli) -> &Path {
    let first = &cli.paths[0];
    if first.is_dir() {
        return first;
    }
    first
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Where to look for an auto-discovered coverage report, most specific first:
/// the tree that was pointed at, its repository root, then the working
/// directory. Anchoring on the scanned tree keeps `crap /other/repo` from
/// reading whatever report happens to sit in the caller's cwd.
fn discovery_roots(cli: &Cli, repo: Option<&Path>) -> Vec<PathBuf> {
    let base = scan_dir(cli);
    let mut roots = vec![base.to_owned()];
    for root in repo.into_iter().chain([Path::new(".")]) {
        if !roots.iter().any(|known| known == root) {
            roots.push(root.to_path_buf());
        }
    }
    roots
}

fn diff_source(cli: &Cli) -> String {
    match (&cli.diff, &cli.diff_file) {
        (Some(rev), _) => rev.clone(),
        (_, Some(path)) if path.as_os_str() == "-" => "stdin".to_string(),
        (_, Some(path)) => path.display().to_string(),
        _ => String::new(),
    }
}

fn load_coverage(cli: &Cli, repo: Option<&Path>) -> Result<Option<Coverage>, String> {
    if cli.no_coverage {
        return Ok(None);
    }
    if !cli.coverage.is_empty() {
        return Coverage::load_all(&cli.coverage).map(Some);
    }
    coverage::auto_discover(&discovery_roots(cli, repo))
        .as_deref()
        .map(Coverage::load)
        .transpose()
}

/// The files to scan, and how many entries could not even be listed.
fn collect(cli: &Cli, repo: Option<&Path>) -> Result<(Vec<File>, usize), String> {
    // A typo'd path must not look like a clean report.
    for path in &cli.paths {
        if !path.exists() {
            return Err(format!("no such path: {}", path.display()));
        }
    }

    let tests: &[&str] = if cli.include_tests { &[] } else { TEST_SKIP };
    let patterns = ALWAYS_SKIP
        .iter()
        .chain(tests)
        .copied()
        .chain(cli.exclude.iter().map(String::as_str));

    // Overrides are whitelists unless prefixed with `!`, and a single
    // whitelist turns the whole set into an allow-list, so every pattern here
    // is negated into an ignore rule.
    let mut overrides = OverrideBuilder::new(".");
    for pattern in patterns {
        overrides
            .add(&format!("!{pattern}"))
            .map_err(|e| format!("bad exclude pattern {pattern}: {e}"))?;
    }
    let overrides = overrides
        .build()
        .map_err(|e| format!("bad exclude patterns: {e}"))?;

    let mut builder = WalkBuilder::new(&cli.paths[0]);
    for path in &cli.paths[1..] {
        builder.add(path);
    }
    builder
        .hidden(true)
        .parents(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .overrides(overrides);

    let root = repo.unwrap_or(scan_dir(cli)).canonicalize().ok();
    let mut files = Vec::new();
    let mut unwalkable = 0;
    let mut seen = HashSet::new();
    for entry in builder.build() {
        let Ok(entry) = entry else {
            unwalkable += 1;
            continue;
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(lang) = Lang::from_path(path) else {
            continue;
        };
        let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        // `crap src src/main.rs` names one file twice.
        if !seen.insert(real.clone()) {
            continue;
        }
        let inside = root.as_ref().and_then(|root| real.strip_prefix(root).ok());
        files.push(File {
            path: path.to_path_buf(),
            display: crap_cli::normalize_path(&path.to_string_lossy()),
            scanned: Scanned {
                name: crap_cli::normalize_path(&inside.unwrap_or(path).to_string_lossy()),
                real,
            },
            lang,
        });
    }
    Ok((files, unwalkable))
}
