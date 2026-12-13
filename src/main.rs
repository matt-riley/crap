use clap::{Parser, ValueEnum};
use crap_cli::baseline::Baseline;
use crap_cli::coverage::{self, Coverage};
use crap_cli::diff::{self, Changed};
use crap_cli::lang::Lang;
use crap_cli::report::{CovInfo, DiffInfo, Dropped, Finding, Report, Summary};
use crap_cli::score::{self, Options};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use rayon::prelude::*;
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
    #[arg(long, default_value_t = 30.0, value_name = "N")]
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
    let coverage = load_coverage(cli)?;
    let baseline = cli.baseline.as_deref().map(Baseline::load).transpose()?;
    let changed = load_diff(cli)?;
    if changed.is_none() && baseline.as_ref().is_some_and(|b| b.diff_filtered) {
        return Err(
            "a full scan needs a complete baseline; regenerate without --diff or --diff-file"
                .into(),
        );
    }
    let files = collect(cli)?;

    let parsed: Vec<Parsed> = files
        .par_iter()
        .map_init(TreeSitter::new, |parser, file| {
            parse_file(parser, file, cli)
        })
        .collect();

    let mut scored = Vec::new();
    let mut covered_files = 0usize;
    let mut diff_files = 0usize;
    let mut total_functions = 0;
    for file in &parsed {
        let lines = coverage.as_ref().and_then(|c| c.file_lines(&file.path));
        if lines.is_some() {
            covered_files += 1;
        }
        // Match the diff once per file rather than once per function.
        let ranges = changed.as_ref().and_then(|c| c.ranges_for(&file.path));
        if ranges.is_some() {
            diff_files += 1;
        }
        total_functions += file.funcs.len();
        for func in &file.funcs {
            if changed.is_some()
                && !ranges.is_some_and(|r| diff::overlaps(r, func.line, func.end_line))
            {
                continue;
            }
            let cov = lines.and_then(|l| coverage::pct_in(l, func.line, func.end_line));
            scored.push(to_finding(
                file,
                func,
                cov,
                cli.threshold,
                baseline.as_ref(),
            ));
        }
    }

    let summary = summarize(&scored, &parsed, total_functions, cli.threshold);
    scored.sort_by(|a, b| {
        b.crap
            .partial_cmp(&a.crap)
            .unwrap_or(std::cmp::Ordering::Equal)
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
            files_matched: covered_files,
        }),
        diff: changed.as_ref().map(|c| DiffInfo {
            source: diff_source(cli),
            files: c.files,
            matched_files: diff_files,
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
        match cli.format {
            Format::Json => println!("{}", report.render_json(cli.max_tokens, cli.top)),
            Format::Github => print!("{}", report.render_github(cli.top)),
            Format::Summary => println!("{}", report.render_json(0, 0)),
            Format::Text => print!("{}", report.render_text(cli.top)),
        }
    }

    if (cli.fail_above && !report.ok) || (cli.fail_on_regression && report.summary.regressed > 0) {
        return Ok(ExitCode::from(1));
    }
    Ok(ExitCode::SUCCESS)
}

struct File {
    path: PathBuf,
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

fn to_finding(
    file: &Parsed,
    func: &score::Func,
    cov: Option<f64>,
    threshold: f64,
    baseline: Option<&Baseline>,
) -> Finding {
    let crap = score::crap(func.cc, cov);
    let rounded = round1(crap);
    let before = baseline.and_then(|b| b.before(&file.path, func.scope.as_deref(), &func.name));
    // Only offenders can regress, so a baseline captured without `--all`
    // still works: absent there means newly over the line.
    let regressed = baseline.is_some()
        && crap > threshold
        && before.is_none_or(|before| rounded > round1(before));
    Finding {
        file: file.path.clone(),
        line: func.line,
        name: func.name.clone(),
        scope: func.scope.clone(),
        sig: func.sig.clone(),
        cc: func.cc,
        cov: cov.map(round1),
        crap: rounded,
        before: before.map(round1),
        regressed,
        sev: score::severity(crap, threshold),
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
fn load_diff(cli: &Cli) -> Result<Option<Changed>, String> {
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
        return Ok(Some(Changed::parse(&text)));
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
fn discovery_roots(cli: &Cli) -> Vec<PathBuf> {
    let base = scan_dir(cli);
    let mut roots = vec![base.to_owned()];
    for root in diff::toplevel(base).into_iter().chain([PathBuf::from(".")]) {
        if !roots.contains(&root) {
            roots.push(root);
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

fn load_coverage(cli: &Cli) -> Result<Option<Coverage>, String> {
    if cli.no_coverage {
        return Ok(None);
    }
    if !cli.coverage.is_empty() {
        return Coverage::load_all(&cli.coverage).map(Some);
    }
    coverage::auto_discover(&discovery_roots(cli))
        .as_deref()
        .map(Coverage::load)
        .transpose()
}

fn collect(cli: &Cli) -> Result<Vec<File>, String> {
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

    let mut files = Vec::new();
    for entry in builder.build() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(lang) = Lang::from_path(path) else {
            continue;
        };
        files.push(File {
            path: path.to_path_buf(),
            display: crap_cli::normalize_path(&path.to_string_lossy()),
            lang,
        });
    }
    Ok(files)
}
