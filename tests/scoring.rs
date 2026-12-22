//! End-to-end checks: the language specs against hand-counted complexity, and
//! the JSON contract against the token budget.

use crap_cli::lang::Lang;
use crap_cli::score::{self, Options};
use std::process::Command;
use tree_sitter::Parser;

fn discover(file: &str, lang: Lang, include_tests: bool) -> Vec<score::Func> {
    let src = std::fs::read(format!("tests/fixtures/{file}")).expect("fixture");
    let mut parser = Parser::new();
    parser.set_language(&lang.grammar()).expect("grammar loads");
    let tree = parser.parse(&src, None).expect("parses");
    let funcs = score::discover(
        &tree,
        &src,
        lang,
        Options {
            include_tests,
            snippet: false,
        },
    );
    assert!(!funcs.is_empty(), "{file} produced no functions");
    funcs
}

fn cc(file: &str, lang: Lang) -> Vec<(String, u32)> {
    discover(file, lang, false)
        .into_iter()
        .map(|f| (f.name, f.cc))
        .collect()
}

/// Each fixture annotates its functions with the complexity a human counts by
/// hand. A wrong node kind in the spec fails here.
#[test]
fn rust_complexity_matches_the_hand_count() {
    let got = cc("sample.rs", Lang::Rust);
    for (name, expected) in [
        ("trivial", 1),
        ("binary_ops", 3),
        ("question", 2),
        ("outer", 2),
        ("inner", 2),
        ("matcher", 4),
        ("method", 3),
    ] {
        let found = got.iter().find(|(n, _)| n == name).unwrap_or_else(|| {
            panic!(
                "{name} not discovered; found {:?}",
                got.iter().map(|(n, _)| n).collect::<Vec<_>>()
            )
        });
        assert_eq!(found.1, expected, "{name} complexity");
    }
}

#[test]
fn go_complexity_matches_the_hand_count() {
    let got = cc("sample.go", Lang::Go);
    for (name, expected) in [
        ("Trivial", 1),
        ("BinaryOps", 3),
        ("Outer", 2),
        ("f", 2),
        ("Switcher", 4),
        ("Selector", 3),
        ("Method", 3),
    ] {
        let found = got.iter().find(|(n, _)| n == name).unwrap_or_else(|| {
            panic!(
                "{name} not discovered; found {:?}",
                got.iter().map(|(n, _)| n).collect::<Vec<_>>()
            )
        });
        assert_eq!(found.1, expected, "{name} complexity");
    }
}

#[test]
fn lua_complexity_matches_the_hand_count() {
    let got = cc("sample.lua", Lang::Lua);
    for (name, expected) in [
        ("M.trivial", 1),
        ("M.binary_ops", 3),
        ("M.outer", 2),
        ("inner", 2),
        ("M.loops", 4),
        ("M.chained", 4),
    ] {
        let found = got.iter().find(|(n, _)| n == name).unwrap_or_else(|| {
            panic!(
                "{name} not discovered; found {:?}",
                got.iter().map(|(n, _)| n).collect::<Vec<_>>()
            )
        });
        assert_eq!(found.1, expected, "{name} complexity");
    }
}

#[test]
fn typescript_complexity_matches_the_hand_count() {
    let got = cc("sample.ts", Lang::Ts);
    for (name, expected) in [
        ("trivial", 1),
        ("binaryOps", 3),
        ("nullish", 2),
        ("switcher", 4),
        ("outer", 2),
        ("inner", 2),
        ("run", 3),
        ("value", 1),
        ("guard", 2),
        ("handler", 2),
    ] {
        let found = got.iter().find(|(n, _)| n == name).unwrap_or_else(|| {
            panic!(
                "{name} not discovered; found {:?}",
                got.iter().map(|(n, _)| n).collect::<Vec<_>>()
            )
        });
        assert_eq!(found.1, expected, "{name} complexity");
    }
}

#[test]
fn test_code_is_skipped_by_default_and_included_on_request() {
    let without = cc("sample.rs", Lang::Rust);
    assert!(!without.iter().any(|(n, _)| n == "test_helper"));
    // `#[cfg(not(test))]` is compiled outside test builds: production code.
    assert!(without.iter().any(|(n, _)| n == "outside_tests_only"));
    assert!(!without.iter().any(|(n, _)| n == "inside_tests_only"));

    let with: Vec<String> = discover("sample.rs", Lang::Rust, true)
        .into_iter()
        .map(|f| f.name)
        .collect();
    assert!(with.contains(&"test_helper".to_string()), "found {with:?}");
    assert!(
        with.contains(&"inside_tests_only".to_string()),
        "found {with:?}"
    );
}

#[test]
fn class_and_impl_scopes_are_captured() {
    let method = discover("sample.ts", Lang::Ts, false)
        .into_iter()
        .find(|f| f.name == "run")
        .expect("run");
    assert_eq!(method.scope.as_deref(), Some("Service"));

    let rust = discover("sample.rs", Lang::Rust, false)
        .into_iter()
        .find(|f| f.name == "method")
        .expect("method");
    assert_eq!(rust.scope.as_deref(), Some("impl Widget"));
}

#[test]
fn signatures_are_opt_in() {
    let plain = discover("sample.ts", Lang::Ts, false);
    assert!(plain.iter().all(|f| f.sig.is_none()));

    let src = std::fs::read("tests/fixtures/sample.ts").unwrap();
    let mut parser = Parser::new();
    parser.set_language(&Lang::Ts.grammar()).unwrap();
    let tree = parser.parse(&src, None).unwrap();
    let with = score::discover(
        &tree,
        &src,
        Lang::Ts,
        Options {
            include_tests: false,
            snippet: true,
        },
    );
    let run = with.iter().find(|f| f.name == "run").expect("run");
    assert_eq!(
        run.sig.as_deref().unwrap().split(" //").next().unwrap(),
        "run(x: number): number {"
    );
}

fn run_cli(args: &[&str]) -> (String, i32) {
    let output = Command::new(env!("CARGO_BIN_EXE_crap"))
        .args(args)
        .output()
        .expect("binary runs");
    (
        String::from_utf8(output.stdout).expect("utf8"),
        output.status.code().unwrap_or(-1),
    )
}

/// A scratch directory for a test, cleared first so a stale run cannot colour
/// a fresh one.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn json_stays_inside_the_token_budget() {
    let (out, code) = run_cli(&[
        "tests/fixtures",
        "--include-tests",
        "--coverage",
        "tests/fixtures/lcov.info",
        "--all",
        "--top",
        "1000",
        "--max-tokens",
        "200",
    ]);
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    assert!(
        out.len().div_ceil(4) <= 200,
        "budget blown: {} chars",
        out.len()
    );
    assert!(
        parsed["dropped"]["not_shown"].as_u64().unwrap() > 0,
        "nothing was dropped"
    );
    assert!(parsed["summary"]["functions"].as_u64().unwrap() > 0);
}

#[test]
fn tiny_budgets_still_emit_valid_json() {
    for budget in ["1", "40", "90"] {
        let (out, _) = run_cli(&["tests/fixtures", "--include-tests", "--max-tokens", budget]);
        serde_json::from_str::<serde_json::Value>(&out)
            .unwrap_or_else(|e| panic!("budget {budget} produced invalid JSON: {e}\n{out}"));
    }
}

#[test]
fn no_coverage_means_worst_case_and_is_labelled() {
    let (out, _) = run_cli(&[
        "tests/fixtures",
        "--include-tests",
        "--no-coverage",
        "--all",
        "--top",
        "3",
    ]);
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    assert!(parsed["coverage"].is_null());
    let findings = parsed["findings"].as_array().unwrap();
    assert!(!findings.is_empty());
    for finding in findings {
        assert!(finding["cov"].is_null());
        let cc = finding["cc"].as_f64().unwrap();
        let crap = finding["crap"].as_f64().unwrap();
        // cc² + cc, within rounding
        assert!(
            (crap - (cc * cc + cc)).abs() < 0.2,
            "cc {cc} -> crap {crap}"
        );
    }
}

#[test]
fn the_threshold_filters_and_reports_what_it_hid() {
    let (all, _) = run_cli(&[
        "tests/fixtures",
        "--include-tests",
        "--no-coverage",
        "--all",
        "--top",
        "1000",
    ]);
    let (gated, _) = run_cli(&[
        "tests/fixtures",
        "--include-tests",
        "--no-coverage",
        "--top",
        "1000",
    ]);
    let all: serde_json::Value = serde_json::from_str(&all).unwrap();
    let gated: serde_json::Value = serde_json::from_str(&gated).unwrap();
    assert!(
        all["findings"].as_array().unwrap().len() > gated["findings"].as_array().unwrap().len()
    );
    assert!(gated["dropped"]["below_threshold"].as_u64().unwrap() > 0);
}

#[test]
fn a_bad_coverage_path_is_an_error_not_a_silent_zero() {
    let (_, code) = run_cli(&["tests/fixtures", "--coverage", "does-not-exist.info"]);
    assert_eq!(code, 2);
}

/// Full chain: parse -> attribute coverage -> score -> JSON. The report names
/// `src/sample.rs`, so that is where the file has to be. `lcov.info` marks
/// lines 2-4 covered and 6-7 not, and `sample.rs` puts `trivial` on line 2, so
/// it must come out fully covered and score exactly its complexity of 1.
#[test]
fn coverage_is_attributed_to_the_right_functions() {
    let dir = scratch("crap-attribution-fixture");
    std::fs::create_dir(dir.join("src")).unwrap();
    std::fs::copy("tests/fixtures/sample.rs", dir.join("src/sample.rs")).unwrap();
    let (out, code) = run_cli(&[
        dir.to_str().unwrap(),
        "--coverage",
        "tests/fixtures/lcov.info",
        "--all",
        "--top",
        "100",
    ]);
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(parsed["coverage"]["format"], "lcov");

    let findings = parsed["findings"].as_array().unwrap();
    let trivial = findings
        .iter()
        .find(|f| f["name"] == "trivial")
        .expect("trivial");
    assert_eq!(trivial["cov"], 100.0);
    assert_eq!(trivial["crap"], 1.0);
    assert_eq!(trivial["sev"], "ok");

    // Past line 7 the report says nothing, which is `null`, not 0%: an
    // unmentioned function is unmeasured rather than proven untested.
    let matcher = findings
        .iter()
        .find(|f| f["name"] == "matcher")
        .expect("matcher");
    assert!(matcher["cov"].is_null());
    assert_eq!(matcher["crap"], 20.0); // cc 4 scored as uncovered
}

#[test]
fn a_missing_path_is_an_error_not_a_clean_report() {
    let (out, code) = run_cli(&["definitely/not/here"]);
    assert_eq!(code, 2, "reported {out}");
    assert!(out.is_empty());
}

#[test]
fn unparseable_files_are_reported_rather_than_scored_as_empty() {
    let dir = scratch("crap-unparsed-fixture");
    std::fs::write(dir.join("broken.rs"), "fn (((( \nif if if\n").unwrap();

    let (out, code) = run_cli(&[dir.to_str().unwrap(), "--no-coverage"]);
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(parsed["summary"]["unparsed"], 1);

    // and a clean run doesn't pay for the field at all
    let (clean, _) = run_cli(&["src", "--top", "1"]);
    let clean: serde_json::Value = serde_json::from_str(&clean).unwrap();
    assert!(clean["summary"].get("unparsed").is_none());
}

/// A patch touching the body of `outer` (line 13) must report `outer` and its
/// nested closure but leave the untouched `matcher` and `method` alone.
#[test]
fn diff_mode_scores_only_the_functions_a_patch_touched() {
    let (out, code) = run_cli(&[
        "tests/fixtures/sample.rs",
        "--diff-file",
        "tests/fixtures/changed.diff",
        "--no-coverage",
        "--all",
        "--top",
        "100",
    ]);
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

    assert_eq!(parsed["diff"]["matched_files"], 1);
    let names: Vec<&str> = parsed["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"outer"), "found {names:?}");
    assert!(
        names.contains(&"inner"),
        "the nested closure is in the changed span"
    );
    assert!(!names.contains(&"matcher"), "matcher was not touched");
    assert!(!names.contains(&"trivial"), "trivial was not touched");

    // the whole file was still scanned, and the untouched remainder is accounted for
    assert_eq!(parsed["summary"]["functions"], 8);
    assert_eq!(parsed["diff"]["functions"], 2);
    assert_eq!(parsed["dropped"]["unchanged"], 6);
    assert_eq!(parsed["coverage"], serde_json::Value::Null);
}

#[test]
fn a_patch_that_matches_nothing_reports_zero_rather_than_everything() {
    let dir = scratch("crap-unmatched-diff");
    let patch = dir.join("other.diff");
    std::fs::write(&patch, "+++ b/somewhere/else.ts\n@@ -0,0 +1,1 @@\n+x\n").unwrap();

    let (out, code) = run_cli(&[
        "tests/fixtures",
        "--diff-file",
        patch.to_str().unwrap(),
        "--no-coverage",
        "--all",
    ]);
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(parsed["diff"]["files"], 1);
    assert_eq!(
        parsed["diff"]["matched_files"], 0,
        "the mismatch must be visible"
    );
    assert!(parsed["findings"].as_array().unwrap().is_empty());
}

/// The git path, end to end: a real repo, a real commit, a real change.
#[test]
fn diff_mode_reads_git_and_includes_untracked_files() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skipping: git not available");
        return;
    }
    let dir = scratch("crap-git-diff-fixture");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    std::fs::write(dir.join("clean.rs"), "fn untouched() -> i32 { 1 }\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    // one modified tracked file and one brand new untracked file
    std::fs::write(
        dir.join("clean.rs"),
        "fn untouched() -> i32 { 1 }\nfn edited(a: bool) -> i32 { if a { 1 } else { 0 } }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("brand_new.rs"),
        "fn fresh(a: bool, b: bool) -> bool { a && b }\n",
    )
    .unwrap();

    let (out, code) = run_cli(&[dir.to_str().unwrap(), "--diff", "--all", "--top", "100"]);
    assert_eq!(code, 0, "{out}");
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    let names: Vec<&str> = parsed["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"edited"), "found {names:?}");
    assert!(
        names.contains(&"fresh"),
        "untracked files count as new: {names:?}"
    );
    assert!(!names.contains(&"untouched"), "found {names:?}");
    assert_eq!(parsed["diff"]["source"], "HEAD");
}

/// git answers some failures with its entire usage text. A wrong rev must not
/// dump that into a caller's context window.
#[test]
fn git_failures_are_quoted_briefly() {
    let dir = scratch("crap-not-a-repo");
    // Skip if this machine really does have a repo at /tmp.
    if Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(&dir)
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipping: temp dir is inside a git repository");
        return;
    }

    let out = Command::new(env!("CARGO_BIN_EXE_crap"))
        .args([dir.to_str().unwrap(), "--diff"])
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.len() < 300,
        "error output was {} bytes: {stderr}",
        stderr.len()
    );
    assert!(
        stderr.to_lowercase().contains("not a git repository"),
        "{stderr}"
    );
    assert!(
        stderr.contains("--diff-file"),
        "the error should say what to do instead"
    );
}

#[test]
fn text_format_honours_top() {
    let (out, code) = run_cli(&[
        "tests/fixtures",
        "--include-tests",
        "--no-coverage",
        "--all",
        "--top",
        "2",
        "--format",
        "text",
    ]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        out.lines().filter(|l| l.contains("cc ")).count(),
        2,
        "{out}"
    );
    assert!(out.contains("withheld by --top"), "{out}");
}

/// A baseline turns "is this score high?" into "did this change make it
/// worse?", which is the gate people want on a branch.
#[test]
fn a_partial_diff_baseline_is_valid_only_for_diff_scans() {
    let dir = scratch("crap-diff-baseline");
    let path = dir.join("baseline.json");
    let scan = [
        "tests/fixtures",
        "--include-tests",
        "--no-coverage",
        "--threshold",
        "5",
    ];
    let diff = ["--diff-file", "tests/fixtures/changed.diff"];
    let (report, status) = run_cli(&[&scan[..], &diff].concat());
    assert_eq!(status, 0);
    let doc: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert!(doc["dropped"]["unchanged"].as_u64().unwrap() > 0);
    assert_eq!(doc["diff"]["functions"], 2);
    std::fs::write(&path, report).unwrap();

    let gate = ["--baseline", path.to_str().unwrap(), "--fail-on-regression"];
    assert_eq!(run_cli(&[&scan[..], &gate, &diff].concat()).1, 0);
    assert_eq!(run_cli(&[&scan[..], &gate].concat()).1, 2);
}

#[test]
fn truncated_baselines_are_input_errors_not_regressions() {
    let dir = scratch("crap-truncated-baseline");
    let file = dir.join("code.rs");
    std::fs::write(&file, "fn a() {}\nfn b() {}\n").unwrap();
    let baseline = dir.join("baseline.json");
    let args = [file.to_str().unwrap(), "--no-coverage", "--threshold", "1"];
    for (top, budget, expected) in [("1", "0", 2), ("2", "1", 2), ("2", "0", 0)] {
        let (report, status) =
            run_cli(&[&args[..], &["--top", top, "--max-tokens", budget]].concat());
        assert_eq!(status, 0);
        std::fs::write(&baseline, report).unwrap();
        let (_, status) = run_cli(
            &[
                &args[..],
                &[
                    "--baseline",
                    baseline.to_str().unwrap(),
                    "--fail-on-regression",
                ],
            ]
            .concat(),
        );
        assert_eq!(status, expected, "top={top}, budget={budget}");
    }
}

#[test]
fn a_baseline_marks_new_and_worse_offenders_and_can_fail_the_run() {
    let dir = scratch("crap-baseline-fixture");
    std::fs::write(
        dir.join("code.rs"),
        "fn big(x: u32) -> u32 {\n    match x {\n        1 => 1,\n        2 => 2,\n        3 => 3,\n        4 => 4,\n        _ => 5,\n    }\n}\n",
    )
    .unwrap();
    let file = format!("{}/code.rs", dir.display()).replace('\\', "/");
    let baseline = dir.join("baseline.json");
    let write_baseline = |crap: Option<&str>| {
        let finding = crap.map_or(String::new(), |crap| {
            format!(
                "{{\"file\":\"{file}\",\"name\":\"big\",\"cc\":6,\"cov\":null,\"crap\":{crap},\"sev\":\"warn\"}}"
            )
        });
        std::fs::write(&baseline, format!("{{\"v\":1,\"findings\":[{finding}]}}")).unwrap();
    };
    let run = || {
        run_cli(&[
            dir.to_str().unwrap(),
            "--no-coverage",
            "--baseline",
            baseline.to_str().unwrap(),
            "--fail-on-regression",
            "--top",
            "10",
        ])
    };

    // Worse than the baseline: flagged, and the run fails on it.
    write_baseline(Some("35.0"));
    let (out, code) = run();
    assert_eq!(code, 1, "regression did not fail the run: {out}");
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(parsed["summary"]["regressed"], 1);
    let big = parsed["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "big")
        .expect("big");
    assert_eq!(big["before"], 35.0);
    assert_eq!(big["regressed"], true);

    // The same score as the baseline: nothing changed, nothing to fail on.
    write_baseline(Some("42.0"));
    let (out, code) = run();
    assert_eq!(code, 0, "an unchanged offender failed the run: {out}");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(parsed["summary"].get("regressed").is_none());

    // Absent from the baseline: a new offender is a regression too.
    write_baseline(None);
    let (out, code) = run();
    assert_eq!(code, 1);
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["summary"]["regressed"], 1);
    assert!(parsed["findings"][0]["before"].is_null());

    // A baseline that cannot be read is an error, not a silent pass.
    let (_, code) = run_cli(&[
        dir.to_str().unwrap(),
        "--no-coverage",
        "--baseline",
        "no-such-baseline.json",
    ]);
    assert_eq!(code, 2);
}

#[test]
fn github_format_emits_workflow_annotations() {
    let dir = scratch("crap-github-fixture");
    std::fs::write(
        dir.join("code.rs"),
        "fn warn(x: u32) -> u32 {\n    match x {\n        1 => 1,\n        2 => 2,\n        3 => 3,\n        4 => 4,\n        _ => 5,\n    }\n}\n\nfn crit(x: u32) -> u32 {\n    match x {\n        1 => 1,\n        2 => 2,\n        3 => 3,\n        4 => 4,\n        5 => 5,\n        6 => 6,\n        7 => 7,\n        8 => 8,\n        _ => 9,\n    }\n}\n",
    )
    .unwrap();

    let (out, code) = run_cli(&[
        dir.to_str().unwrap(),
        "--no-coverage",
        "--format",
        "github",
        "--top",
        "10",
    ]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("::warning file="), "{out}");
    assert!(out.contains("::error file="), "{out}");
    assert!(out.contains("line="), "{out}");
    assert!(
        out.lines().all(|line| line.starts_with("::")),
        "non-annotation line in:\n{out}"
    );
}

/// A file that cannot be read must show up in the summary; silence is
/// indistinguishable from clean code.
#[cfg(unix)]
#[test]
fn an_unreadable_file_is_counted_rather_than_silently_empty() {
    use std::os::unix::fs::PermissionsExt;

    let dir = scratch("crap-unreadable-fixture");
    let path = dir.join("locked.rs");
    std::fs::write(&path, "fn hidden() {}\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let restore = || {
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
    };
    // Root ignores mode bits; only a normal user makes the check meaningful.
    if std::fs::read(&path).is_ok() {
        restore();
        eprintln!("skipping: running as root, permissions are not enforced");
        return;
    }

    let (out, code) = run_cli(&[dir.to_str().unwrap(), "--no-coverage"]);
    restore();
    assert_eq!(code, 0, "{out}");
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(parsed["summary"]["unreadable"], 1);
    assert_eq!(parsed["summary"]["functions"], 0);
}

/// A scan of another tree must find that tree's report, not the caller's.
#[test]
fn coverage_is_auto_discovered_in_the_scanned_tree() {
    let dir = scratch("crap-autodiscover-fixture");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::copy("tests/fixtures/sample.rs", dir.join("src/sample.rs")).unwrap();
    std::fs::copy("tests/fixtures/lcov.info", dir.join("lcov.info")).unwrap();

    let (out, code) = run_cli(&[dir.to_str().unwrap(), "--top", "3"]);
    assert_eq!(code, 0, "{out}");
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(parsed["coverage"]["files_matched"], 1, "{out}");
}

/// Write `files` under a scratch directory and return its path.
fn tree(name: &str, files: &[(&str, &str)]) -> String {
    let dir = scratch(name);
    for (path, body) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    dir.to_str().unwrap().to_string()
}

fn report(args: &[&str]) -> serde_json::Value {
    let (out, code) = run_cli(&[args, &["--all", "--top", "100", "--max-tokens", "0"]].concat());
    assert_eq!(code, 0, "{out}");
    serde_json::from_str(&out).expect("valid JSON")
}

/// One field of the finding called `name`.
fn field(report: &serde_json::Value, name: &str, field: &str) -> serde_json::Value {
    let findings = report["findings"].as_array().unwrap();
    let mut named = findings.iter().filter(|f| f["name"] == name);
    let found = named
        .next()
        .unwrap_or_else(|| panic!("no {name}: {report}"));
    assert!(named.next().is_none(), "several {name}: {report}");
    found[field].clone()
}

/// The parent ran and the closure inside it never did, so neither may be given
/// any of the other's coverage.
#[test]
fn nested_functions_keep_their_coverage_to_themselves() {
    let source =
        "fn outer() {\n    each(|a| {\n        one();\n        two();\n    });\n    three();\n}\n";
    let lcov = "SF:a.rs\nDA:1,1\nDA:2,1\nDA:3,0\nDA:4,0\nDA:5,1\nDA:6,1\nDA:7,1\n";
    let dir = tree(
        "crap-nested-coverage",
        &[("a.rs", source), ("lcov.info", lcov)],
    );
    let got = report(&[&dir]);
    assert_eq!(field(&got, "outer", "cov"), 100.0);
    assert_eq!(field(&got, "<anonymous>", "cov"), 0.0);
}

/// Loading a module runs `const f = () => {`; that is not a test of `f`.
#[test]
fn defining_a_function_is_not_covering_it() {
    let source = "export const f = (a) => {\n  one();\n  two();\n};\nconst g = () => 1;\n";
    let lcov = "SF:a.ts\nDA:1,1\nDA:2,0\nDA:3,0\nDA:4,1\nDA:5,1\n";
    let dir = tree(
        "crap-definition-coverage",
        &[("a.ts", source), ("lcov.info", lcov)],
    );
    let got = report(&[&dir]);
    assert_eq!(field(&got, "f", "cov"), 0.0);
    // with only a shared line to go on, that line still counts
    assert_eq!(field(&got, "g", "cov"), 100.0);
}

/// `if b {` is the end of one block and the start of the next. The numbers are
/// what `go tool cover -func` prints for this profile.
#[test]
fn go_coverage_counts_statements_and_keeps_blocks_apart() {
    let source = "package a\n\nfunc F(a, b bool) int {\n\tif a {\n\t\treturn 1\n\t}\n\tif b {\n\t\tx := 1\n\t\ty := 2\n\t\treturn x + y\n\t}\n\treturn 2\n}\n";
    let profile = "mode: set\nex.com/a/a.go:3.24,4.7 1 1\nex.com/a/a.go:4.7,6.3 1 0\nex.com/a/a.go:7.2,7.7 1 1\nex.com/a/a.go:7.7,11.3 3 0\nex.com/a/a.go:12.2,12.10 1 1\n";
    let dir = tree(
        "crap-go-blocks",
        &[
            ("a.go", source),
            // shares a basename with the measured file, and is not in the report
            ("cmd/a.go", "package main\n\nfunc G() int { return 1 }\n"),
            ("go.mod", "module ex.com/a\n"),
            ("coverage.out", profile),
        ],
    );
    let got = report(&[&dir]);
    assert_eq!(field(&got, "F", "cov"), 42.9);
    assert!(field(&got, "G", "cov").is_null());
}

#[test]
fn coverage_is_never_borrowed_from_a_namesake() {
    let dir = tree(
        "crap-namesakes",
        &[
            ("a/index.ts", "export function fa() { return 1 }\n"),
            ("b/index.ts", "export function fb() { return 1 }\n"),
            ("lcov.info", "SF:b/index.ts\nDA:1,1\n"),
        ],
    );
    let got = report(&[&dir]);
    assert!(field(&got, "fa", "cov").is_null());
    assert_eq!(field(&got, "fb", "cov"), 100.0);
    assert_eq!(got["coverage"]["files_matched"], 1);
}

/// Every package's own report calls its file `src/i.ts`.
#[test]
fn package_reports_are_read_relative_to_their_package() {
    let dir = tree(
        "crap-packages",
        &[
            ("a/src/i.ts", "export function fa() { return 1 }\n"),
            ("b/src/i.ts", "export function fb() { return 1 }\n"),
            ("a/coverage/lcov.info", "SF:src/i.ts\nDA:1,1\n"),
            ("b/coverage/lcov.info", "SF:src/i.ts\nDA:1,0\n"),
        ],
    );
    let [a, b] = ["a", "b"].map(|p| format!("{dir}/{p}/coverage/lcov.info"));
    let got = report(&[&dir, "--coverage", &a, "--coverage", &b]);
    assert_eq!(field(&got, "fa", "cov"), 100.0);
    assert_eq!(field(&got, "fb", "cov"), 0.0);
}

#[test]
fn every_short_circuit_and_early_exit_is_a_branch() {
    let dir = tree(
        "crap-branches",
        &[
            (
                "a.rs",
                "fn le(a: Option<i32>) { let Some(_x) = a else { return }; }\nfn chain(a: Option<i32>, b: bool) { if let Some(_x) = a && b && b {} }\n",
            ),
            (
                "a.ts",
                "function assign(a: any) { a ||= 1; a &&= 2; a ??= 3; a += 4; }\n",
            ),
        ],
    );
    let got = report(&[&dir]);
    assert_eq!(field(&got, "le", "cc"), 2);
    assert_eq!(field(&got, "chain", "cc"), 4);
    assert_eq!(field(&got, "assign", "cc"), 4);
}

/// Signatures have no body to test, and only real test markers hide code.
#[test]
fn only_production_code_with_a_body_is_scored() {
    let dir = tree(
        "crap-what-is-scored",
        &[
            (
                "a.ts",
                "interface I { a(): void }\nfunction o(a: string): void;\nfunction o(a: any): void {}\nabstract class C { m() {} abstract n(): void }\n",
            ),
            (
                "a.rs",
                "#[cfg(feature = \"latest\")]\nfn latest() {}\n#[cfg(test)]\n// why\nfn helper() {}\n#[cfg(test)]\nimpl X { fn t() {} }\n",
            ),
            ("tests.rs", "fn out_of_line() {}\n"),
            ("whole.rs", "#![cfg(test)]\nfn whole() {}\n"),
        ],
    );
    let got = report(&[&dir]);
    let mut names: Vec<_> = got["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["latest", "m", "o"]);
    assert_eq!(field(&got, "m", "scope"), "C");
}

/// Two `From` impls are both `impl X.from`. A report is its own baseline, so
/// comparing it with itself must find nothing.
#[test]
fn a_report_never_regresses_against_itself() {
    let dir = tree(
        "crap-self-baseline",
        &[(
            "a.rs",
            "impl From<A> for X { fn from(a: A) -> X { match a { 1=>1,2=>1,3=>1,4=>1,5=>1,6=>1,_=>2 } } }\nimpl From<B> for X { fn from(a: B) -> X { match a { 1=>1,2=>1,3=>1,4=>1,_=>2 } } }\n",
        )],
    );
    let baseline = format!("{dir}/baseline.json");
    std::fs::write(&baseline, run_cli(&[&dir]).0).unwrap();
    let (out, code) = run_cli(&[&dir, "--baseline", &baseline, "--fail-on-regression"]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn a_file_named_twice_is_scored_once() {
    let dir = tree("crap-named-twice", &[("a.rs", "fn once() {}\n")]);
    let got = report(&[&dir, &format!("{dir}/a.rs")]);
    assert_eq!(got["summary"]["files"], 1);
    field(&got, "once", "cc");
}

/// `m.rs` is unchanged and `x/m.rs` is not; from inside `src` the first is
/// spelled like a suffix of the second.
#[test]
fn a_diff_from_a_subdirectory_matches_the_right_file() {
    let dir = tree(
        "crap-subdirectory-diff",
        &[
            ("src/m.rs", "fn same() {}\n"),
            ("src/x/m.rs", "fn old() {}\n"),
        ],
    );
    let git = |args: &[&str]| {
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let status = Command::new("git")
            .args(identity)
            .args(args)
            .current_dir(&dir)
            .status();
        assert!(status.expect("git runs").success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    // settings that change what `git diff` prints
    git(&["config", "diff.noprefix", "true"]);
    git(&["config", "diff.relative", "true"]);
    std::fs::write(format!("{dir}/src/x/m.rs"), "fn old() {}\nfn new() {}\n").unwrap();
    std::fs::write(format!("{dir}/untracked.rs"), "fn untracked() {}\n").unwrap();

    let run = |rev: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_crap"))
            .args([".", "--all", "--diff", rev])
            .current_dir(format!("{dir}/src"))
            .output()
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let got = run("HEAD");
    assert_eq!(got["diff"]["files"], 2, "{got}");
    assert_eq!(got["diff"]["matched_files"], 1, "{got}");
    assert_eq!(got["diff"]["functions"], 1, "{got}");
    field(&got, "new", "cc");

    // neither commit in a range contains an untracked file
    assert_eq!(run("HEAD...HEAD")["diff"]["files"], 0);
}

#[test]
fn a_scan_that_finds_nothing_says_so() {
    let dir = tree("crap-empty-scan", &[("README.md", "hi\n")]);
    let out = Command::new(env!("CARGO_BIN_EXE_crap"))
        .arg(&dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no source files"), "{stderr}");
}

#[test]
fn a_threshold_must_be_positive() {
    for threshold in ["0", "-1", "nan", "inf", "x"] {
        let (_, code) = run_cli(&["src", &format!("--threshold={threshold}")]);
        assert_eq!(code, 2, "{threshold}");
    }
}

#[test]
fn text_says_what_the_coverage_was_based_on() {
    let dir = tree(
        "crap-text-coverage",
        &[("a.rs", "fn a() {}\n"), ("lcov.info", "SF:a.rs\nDA:1,1\n")],
    );
    let (with, _) = run_cli(&[&dir, "--format", "text"]);
    assert!(with.contains("matched 1 of 1 file(s)"), "{with}");
    let (without, _) = run_cli(&[&dir, "--format", "text", "--no-coverage"]);
    assert!(without.contains("no coverage report"), "{without}");
}

/// `make` shares every line it has with the function it returns, so it falls
/// back to those shared lines, and still not to the inner function's body.
#[test]
fn a_curried_function_is_not_judged_by_the_one_it_returns() {
    let source =
        "export const make = () => (x: number) => {\n  if (x > 0) return x;\n  return -x;\n};\n";
    let dir = tree(
        "crap-curried",
        &[
            ("a.ts", source),
            ("lcov.info", "SF:a.ts\nDA:1,1\nDA:2,0\nDA:3,0\nDA:4,1\n"),
        ],
    );
    let got = report(&[&dir]);
    assert_eq!(field(&got, "make", "cov"), 100.0);
    assert_eq!(field(&got, "<anonymous>", "cov"), 0.0);
}

/// Outside a repository the scanned tree is the best guess at what a patch is
/// relative to; the caller's directory may hold a namesake.
#[test]
fn a_patch_is_read_relative_to_the_scanned_tree_before_the_cwd() {
    let patch = "--- a/src/m.rs\n+++ b/src/m.rs\n@@ -0,0 +1 @@\n+fn there() {}\n";
    let dir = tree(
        "crap-patch-roots",
        &[
            ("here/src/m.rs", "fn here() {}\n"),
            ("there/src/m.rs", "fn there() {}\n"),
            ("p.diff", patch),
        ],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_crap"))
        .args(["../there", "--all", "--diff-file", "../p.diff"])
        .current_dir(format!("{dir}/here"))
        .output()
        .unwrap();
    let got: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(got["diff"]["matched_files"], 1, "{got}");
    field(&got, "there", "cc");
}

/// Removing a check changes a function as surely as adding one.
#[test]
fn deleting_from_a_function_flags_it() {
    let dir = tree(
        "crap-deletion",
        &[
            (
                "a.rs",
                "fn cut() {\n    go();\n}\n\nfn same() {\n    go();\n}\n",
            ),
            (
                "p.diff",
                "--- a/a.rs\n+++ b/a.rs\n@@ -2 +1,0 @@\n-    if !ok { return; }\n",
            ),
        ],
    );
    let got = report(&[&dir, "--diff-file", &format!("{dir}/p.diff")]);
    assert_eq!(got["diff"]["functions"], 1, "{got}");
    field(&got, "cut", "cc");
}

/// Each body is the only statement of a function; the number is 1 + the
/// branches a human counts in it.
#[test]
fn branches_inside_rust_macros_count() {
    for (body, expected) in [
        ("assert!(a && b || c, \"why {}\", if a { 1 } else { 2 })", 4),
        ("println!(\"{:?} && if ||\", x?)", 2),
        ("vec![match x { 1 => 2, _ => 3 }; 4]", 3),
        ("outer!(inner!(a && b))", 2),
        // arms count, their preconditions are guards and do not
        (
            "tokio::select! { _ = f() => {} Some(v) = g(), if a && !b => { v? } else => c, }",
            6,
        ),
        ("select! { recv(r) -> m => m, default => 0 }", 3),
        // not Rust, so counted by token
        ("matches!(x, Some(n) if n > 0)", 2),
        (
            "json!({ \"k\": a && b, \"l\": match x { 1 if a => 2, _ => 3 } })",
            4,
        ),
        ("info!(?a, k = ?b, &&c, \"m\")", 1),
        ("each!(for<'a> A => impl X for Y)", 1),
        // generated for elsewhere, or data
        ("quote! { if a && b { c? } }", 1),
        (
            "p.peek(Token![while]) | p.peek(Token![||]) | p.peek(Token![if])",
            1,
        ),
        ("quote_block! { if a && b { c? } }", 1),
        ("hashmap! { 1 => 2, 3 => 4 }", 1),
    ] {
        let dir = tree(
            "crap-macro-branches",
            &[("a.rs", &format!("fn f() {{\n    {body}\n}}\n"))],
        );
        assert_eq!(field(&report(&[&dir]), "f", "cc"), expected, "{body}");
    }
}

/// A closure in a macro is a function like any other: own row, own position,
/// own coverage.
#[test]
fn closures_inside_rust_macros_are_scored_on_their_own() {
    let source =
        "fn outer() {\n    assert!(xs.iter().any(|a, b| {\n        a && b\n    }), \"é\");\n}\n";
    let dir = tree(
        "crap-macro-closure",
        &[
            ("a.rs", source),
            (
                "lcov.info",
                "SF:a.rs\nDA:1,1\nDA:2,1\nDA:3,0\nDA:4,1\nDA:5,1\n",
            ),
        ],
    );
    let got = report(&[&dir]);
    assert_eq!(field(&got, "outer", "cc"), 1);
    assert_eq!(field(&got, "outer", "cov"), 100.0);
    assert_eq!(field(&got, "<anonymous>", "cc"), 2);
    assert_eq!(field(&got, "<anonymous>", "line"), 2);
    assert_eq!(field(&got, "<anonymous>", "cov"), 0.0);
}
