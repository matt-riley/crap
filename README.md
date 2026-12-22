# crap

Rank functions by **Change Risk Anti-Patterns** score — the code that is both
complicated *and* untested, and therefore the code most likely to break when
someone touches it.

```console
$ crap src/ --format text
  182.0  cc  13  cov     ?  src/main.rs:126  run
  156.0  cc  12  cov     ?  src/score.rs:57  discover
   90.0  cc   9  cov     ?  src/lang.rs:103  from_path (impl Lang)
```

TypeScript, JavaScript, Rust, Go and Lua, parsed with tree-sitter. Output is
JSON by default and **bounded by a token budget**, because the thing reading it
is usually a model with better things to spend context on.

## The metric

From Alberto Savoia and Bob Evans, popularised by Google's testing blog post
[This Code is CRAP](https://testing.googleblog.com/2011/02/this-code-is-crap.html):

```
CRAP(m) = comp(m)² × (1 − cov(m)/100)³ + comp(m)
```

`comp` is McCabe cyclomatic complexity — `1 + the number of branch sites` in
the function. `cov` is the percentage of the function's instrumented lines that
tests executed. The consequence worth internalising: **coverage matters
cubically, complexity quadratically.** A function of complexity 6 with no tests
scores 42. Cover it completely and it scores 6.

| coverage | complexity 5 | complexity 10 | complexity 20 |
|---|---|---|---|
| 0% | 30 | 110 | 420 |
| 50% | 8.1 | 22.5 | 70 |
| 100% | 5 | 10 | 20 |

crap4j's original guidance: **30 is the crappy line.** At complexity 30 a
function needs 100% coverage to sit on the line; above 30 no amount of testing
saves it and the answer is to refactor. Lower complexities need much less —
complexity 26 needs about 82% coverage, and a complexity-5 function scores
exactly 30 even untested. `crap` reports `warn` above the threshold and `crit`
above twice it (30/60 by default, and the bands scale if you change
`--threshold`).

The summary also reports **crap load**: the minimum work to drag every offender
under the threshold, counting one test per uncovered point plus one
extract-method per threshold's worth of complexity.

## Install

```bash
cargo install --path .
```

## Use

```bash
crap src/                                  # worst offenders, JSON
crap . --coverage lcov.info                # with real coverage
crap src/ --diff                           # only what I have not committed yet
crap src/ --diff 'main...HEAD'             # only what this branch added
crap src/ --format text                    # for humans
crap src/ --fail-above                     # CI gate, exit 1 if anything is over
crap src/ --baseline main.json             # gate on regressions, not absolutes
crap src/ --format github                  # PR annotations for CI
crap src/ --max-tokens 4000 --top 50       # when you want more
```

Coverage is auto-discovered when the flag is omitted, from `lcov.info`,
`coverage/lcov.info`, `target/llvm-cov/lcov.info`, `coverage-final.json`,
`coverage/coverage-final.json`, `cobertura.xml`, `coverage.xml` and
`coverage.out` — looking first in the tree you pointed `crap` at, then at its
repository root, then at the working directory.

`--coverage` is repeatable and reports are merged: entries naming the same
file are combined, hits summed, so a unit and an integration report can be
passed together. Names are read relative to where each report sits, so the
`src/index.ts` in `packages/a/coverage/lcov.info` and the one in
`packages/b/coverage/lcov.info` stay two different files.

### Generating a coverage report

| Language | Command |
|---|---|
| Rust | `cargo llvm-cov --lcov --output-path lcov.info` |
| TS/JS | `vitest run --coverage --coverage.reporter=lcov` (or jest/nyc → `coverage/lcov.info`) |
| Go | `go test -coverprofile=coverage.out ./...` |
| Lua | any tool emitting LCOV or Cobertura |

## What counts as a branch

Complexity is `1 + ` one point per site:

| Language | Counted |
|---|---|
| TS / JS | `if`, `for`, `for…in/of`, `while`, `do`, `case`, `default`, `catch`, `? :`, `&&`, `\|\|`, `??`, `&&=`, `\|\|=`, `??=` |
| Rust | `if`, `while`, `for`, `loop`, each `match` arm, `let … else`, `&&`, `\|\|` (`let` chains included), `?` |
| Go | `if`, `for`, each `case` and `select` clause, `default`, `&&`, `\|\|` |
| Lua | `if`, `elseif`, `while`, `repeat`, `for`, `and`, `or` |

Four rules worth knowing:

- **Nested functions are scored separately.** A closure inside a function does
  not inflate its parent's complexity; both get their own row. Coverage works
  the same way: lines inside the closure count for the closure and not for its
  parent.
- **Rust macro arguments count too.** `assert!(a && b)` has a branch and a
  closure in it is a function. Each `select!` arm counts like a `match` arm.
  Code inside `quote!` and its relatives does not: it runs somewhere else.
- **Defining a function is not covering it.** Loading a module runs the line
  `const f = () => {`, so reports mark it covered whether or not anything calls
  `f`. Lines a function shares with the code around it are left out of its
  coverage, unless they are all it has.
- **Every `match` arm and `case` clause counts**, including `_` and `default`,
  because each one is a path through the function that someone can break.
  Enum-dispatch `match`es therefore score higher than they look — that is the
  intended reading, and it is why `--all` exists.

## No coverage report means worst case

If no coverage file is found, every function is scored as 0% covered, so every
score is the `cc² + cc` upper bound. That is deliberate — a risk metric should
assume the worst until shown otherwise — but it is also the most common way to
misread this tool. The JSON says `"coverage": null` when this happens, and
individual functions get `"cov": null` when the report exists but says nothing
about them. `null` means *unmeasured*; `0.0` means *measured and untested*.

Coverage files name paths relative to wherever their tool ran. `crap` looks for
each name on disk first: from the report's own directory upwards, under a
Cobertura `<source>`, or through the module line in `go.mod`. A name found that
way matches that file only. A name that is not on disk (a report built in a
container, say) is matched when it and the scanned path end the same way and
only one pairing is possible. A shared basename is never enough:
`b/index.ts` says nothing about `a/index.ts`. `coverage.files_matched` in the
summary tells you how many scanned files actually matched — compare it against
`summary.files` before believing anything.

## Scoring only what you changed

During feature work the useful question is "is *my* code risky?", not "is
this repository risky?" — a 900-function codebase will always have offenders
somewhere. `--diff` narrows the report to the functions a branch touched.

```bash
crap src/ --diff                  # uncommitted work (against HEAD)
crap src/ --diff main             # uncommitted work plus the difference from main
crap src/ --diff 'main...HEAD'    # committed work since branching
crap src/ --diff main --fail-above   # fail the build only on my code
crap src/ --diff-file ci.patch    # from a patch, no git required (`-` for stdin)
```

The revspec is passed straight to `git diff`, so anything git understands works.
Git runs from the scanned tree rather than the process's working directory, so
`crap /some/other/repo --diff main` diffs the repo you pointed at.

**What counts as changed.** A function is scored when a line *added* by the diff
falls inside it, or when lines were *deleted* from inside it: dropping a guard
clause changes a function as much as adding one. Deleting a whole function does
not flag its neighbours. Untracked files are included in full, because a new file is
the most likely thing to be written during feature work and `git diff` alone
does not show it. A range (`main...HEAD`) compares two commits, so untracked files
are left out of it.

**The summary keeps its meaning.** `summary.files` and `summary.functions`
always describe the whole scan; `offenders`, `worst`, `mean` and `crap_load`
describe the reported set, which in diff mode is the changed functions. A `diff`
block says what was diffed against and how much of it matched:

```json
"diff": {"source": "main...HEAD", "files": 4, "matched_files": 4, "functions": 12},
"dropped": {"below_threshold": 33, "not_shown": 0, "unchanged": 88}
```

`dropped.unchanged` is the count the diff did not touch, so a narrow report is
never mistaken for a clean one. If `matched_files` is 0, the paths in the diff
did not line up with anything scanned and the empty result means nothing.

## Baselines

`--diff` answers "what did I touch". `--baseline` answers "did I make it
worse", which is the better question once the starting point is not clean:

```bash
crap src/ --coverage lcov.info --max-tokens 0 --top 100000 > baseline.json
crap src/ --coverage lcov.info --baseline baseline.json --fail-on-regression
```

Capture the baseline on main with the same threshold and scan scope. Disable
the token budget and set `--top` high enough to include every offender.
If `dropped.not_shown` is nonzero, `crap` rejects the baseline (exit 2)
rather than treating omitted findings as new regressions. `--all` includes
below-threshold functions but does not remove either limit.

For a full scan, capture the baseline without `--diff` or `--diff-file`.
If the baseline excluded unchanged functions, a full scan rejects it (exit 2).
Diff scans still accept it, but comparing different diffs can flag functions
that were absent from the original diff as new.

Functions are matched by file, scope and name rather than line, so unrelated
edits cannot fake a regression. Functions that share all three (two `From`
impls, a getter and its setter, closures) are matched by score.
Recapture the baseline when you upgrade `crap`: a version that measures
coverage or complexity more accurately moves scores your code did not. An offender is marked `regressed` when it
scored worse than in the baseline or was not there at all; findings carry a
`before` score and `summary.regressed` counts them. Only offenders can
regress, so a baseline captured without `--all` still works — absent then just
means newly over the line.

## Output

JSON is the default and it is budgeted. The preamble (summary, coverage status)
always ships; findings are added worst-first until `--top` or the token budget
is reached; then a `dropped` block says what was withheld and why:

```json
{
  "v": 1,
  "ok": false,
  "coverage": {"source": "lcov.info", "format": "lcov", "files_matched": 118},
  "summary": {"files": 128, "functions": 1204, "offenders": 12, "worst": 156.0,
              "mean": 3.41, "crap_load": 47, "threshold": 30},
  "findings": [
    {"file": "src/foo.rs", "line": 24, "name": "bar", "scope": "impl Foo",
     "cc": 12, "cov": 0.0, "crap": 156.0, "sev": "crit"}
  ],
  "dropped": {"below_threshold": 1147, "not_shown": 4}
}
```

`below_threshold` means "re-run with `--all`"; `not_shown` means "raise
`--top` or `--max-tokens`". A `summary.unparsed` count appears only when
tree-sitter hit syntax errors, so a file that failed to parse can never be
mistaken for a file with nothing wrong in it. Tokens are estimated as `chars / 4`. If the budget is
too small even for the preamble and dropped counts, the report still includes
both and returns an empty findings array. `--max-tokens 0` disables the budget,
leaving `--top` as the only cap; `--format summary` prints the preamble with no
findings at all.

`--format text` is a one-line-per-finding table and `--format github` emits
workflow annotations instead, so CI shows findings on the pull request. Neither
is token-budgeted; `--top` applies to every format.

Paths stay relative, so the output is portable and short. `--snippet` adds the
declaration's first line when you need to see the shape of the thing without
opening the file.

## Exit codes

`0` report produced, `1` `--fail-above` tripped or `--fail-on-regression`
found a new or worse offender, `2` error (unreadable coverage file, an
unreadable baseline, a bad exclude pattern, a path that does not exist, a git
command that failed). `"ok"` in the JSON carries the
same verdict, so a model never has to infer it from a status code.

## Skips

Always skipped: `node_modules/`, `target/`, `dist/`, `build/`, `out/`,
`vendor/`, `coverage/`, `__pycache__/`, plus anything git-ignored.

Skipped unless `--include-tests`: `tests/`, `test/`, `__tests__/`, `spec/`,
`testdata/`, `*.test.*`, `*.spec.*`, `*_test.go`, `*_test.lua`, `*_spec.lua`,
`tests.rs`, `*_tests.rs`, and in Rust anything under `#[cfg(test)]` or
`#[test]` (`#[tokio::test]` and `#[rstest]` too). Signatures without a body
(interface members, overloads, abstract methods) are not functions to score. Test code is complex by nature and is not what
anyone means by risky untested logic. Note that these are path patterns matched
against the path as printed — `crap tests/` finds nothing without
`--include-tests`. A scan that finds no files says so on stderr.

`--exclude` takes further gitignore-style patterns.

## Limitations

- A baseline is a snapshot, not a ratchet: code that grows slowly while
  staying under the threshold trips neither gate.
- JavaScript is parsed with the TypeScript/TSX grammars rather than a dedicated
  JS grammar. Fine in practice; add `tree-sitter-javascript` if it ever isn't.
- Rust macro arguments that are not themselves Rust (`json!`, a `matches!` with a
  guard) are counted token by token, which finds branches but not closures.
  Code a macro generates is never seen.
- Coverage is line-based (Go's is statement-based, and matches `go tool cover
  -func`), so a function with a single untested line inside a covered block
  scores exactly that line as uncovered.

## Releasing

Releases go out through [matt-riley-ci](https://github.com/matt-riley/matt-riley-ci).
Conventional commits on `main` drive release-please; merging its release PR
creates the release and its tag, and the same run builds the four platform
binaries, uploads them, and publishes the release.

The release is created as a draft so the assets land before it goes public,
with `force-tag-creation` so the tag exists immediately. Both halves matter:
release-please looks up its previous release by tag commit, and a draft whose
tag has not been created yet is invisible to that lookup — the run then treats
every commit as unreleased and opens another release PR, forever. `.pi/verify`
asserts the pairing.

The tap is updated by `homebrew.yml`, which has to run on the release tag
itself: `homebrew-formula.yml` only trusts a run whose ref is
`refs/tags/<tag>`. A tag created with `GITHUB_TOKEN` starts no workflow, so
`release.yml` dispatches it with `gh workflow run --ref <tag>` --
`workflow_dispatch` being the one event `GITHUB_TOKEN` can still raise. That in
turn means tags must look like `v1.2.3`, which is why
`release-please-config.json` sets `include-component-in-tag: false`; the Rust
strategy would otherwise tag `crap-cli-v0.1.1`, which the publisher rejects.

If the tag scheme ever changes again, migrate the existing tags with it.
release-please matches its own releases by tag, and a release it cannot match
is one it cannot use as a baseline — with no baseline it proposes a release
containing the entire history rather than nothing.

`crap` installs with `brew install matt-riley/tools/crap`.

The tap only works from a public repository with anonymously downloadable
release assets. Publishing runs on an installation token minted from the tap
GitHub App — the same one the GoReleaser repos use — so the repository needs
the `APP_ID` variable and `PRIVATE_KEY` secret, not a long-lived PAT. A
`HOMEBREW_TAP_GITHUB_TOKEN` (or `TAP_TOKEN`) secret still works as a fallback;
with neither configured the release fails rather than quietly skipping the tap.

## Development

```bash
mise run coverage    # cargo llvm-cov -> lcov.info
mise run self-scan   # score crap against its own source, fail above 30
mise run ci          # fmt + clippy + tests + build + self-scan
.pi/verify           # the above, plus workflow checks and packaging
```

The self-scan is the tool's own gate: CI runs the test suite under
`cargo llvm-cov`, then `crap src --coverage lcov.info --fail-above`. A
complicated function that arrives without tests fails the build.

The fixtures in `tests/fixtures/` annotate each function with the complexity a
human counts by hand; a wrong node kind in a language spec fails there.
