//! Baseline comparison: score against a report captured earlier, so a run can
//! be judged by whether it made anything worse rather than by absolute score.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

/// Only the fields needed to identify a function and remember its score. A
/// full report is accepted; unknown fields are ignored.
#[derive(Deserialize)]
struct BaselineFinding {
    file: String,
    name: String,
    #[serde(default)]
    scope: Option<String>,
    crap: f64,
}

#[derive(Deserialize)]
struct Document {
    #[serde(default)]
    dropped: crate::report::Dropped,
    findings: Vec<BaselineFinding>,
}

type Key = (String, Option<String>, String);

pub struct Baseline {
    /// Every score recorded under a key: names are not unique, so closures,
    /// getter/setter pairs and `From` impls all share one.
    scores: HashMap<Key, Vec<f64>>,
    /// The capture excluded functions outside its diff.
    pub diff_filtered: bool,
}

impl Baseline {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read baseline {}: {e}", path.display()))?;
        let document: Document = serde_json::from_str(&text)
            .map_err(|e| format!("cannot parse baseline {}: {e}", path.display()))?;
        let omitted = document.dropped.not_shown;
        if omitted > 0 {
            let noun = if omitted == 1 { "finding" } else { "findings" };
            return Err(format!(
                "baseline {} omitted {omitted} {noun}; regenerate with --max-tokens 0 and a larger --top",
                path.display()
            ));
        }
        let mut scores: HashMap<Key, Vec<f64>> = HashMap::new();
        for f in document.findings {
            scores
                .entry((f.file, f.scope, f.name))
                .or_default()
                .push(f.crap);
        }
        Ok(Self {
            diff_filtered: document.dropped.unchanged > 0,
            scores,
        })
    }

    /// The score each function had in the baseline, keyed on identity rather
    /// than line number so edits elsewhere cannot fake a regression. Pass every
    /// function in the scan: ones sharing a name are told apart by what is left
    /// once the others are accounted for.
    pub fn before(&self, functions: &[(&str, Option<&str>, &str, f64)]) -> Vec<Option<f64>> {
        let mut groups: HashMap<Key, Vec<usize>> = HashMap::new();
        for (i, (file, scope, name, _)) in functions.iter().enumerate() {
            let key = (
                file.to_string(),
                scope.map(str::to_string),
                name.to_string(),
            );
            if self.scores.contains_key(&key) {
                groups.entry(key).or_default().push(i);
            }
        }
        let mut out = vec![None; functions.len()];
        for (key, members) in groups {
            pair(&self.scores[&key], &members, functions, &mut out);
        }
        out
    }
}

/// Unchanged scores pair with themselves; whatever remains pairs worst with
/// worst, so a leftover is a new function.
fn pair(
    scores: &[f64],
    members: &[usize],
    functions: &[(&str, Option<&str>, &str, f64)],
    out: &mut [Option<f64>],
) {
    let mut left = scores.to_vec();
    let mut changed = Vec::new();
    for &i in members {
        match left.iter().position(|score| *score == functions[i].3) {
            Some(at) => out[i] = Some(left.swap_remove(at)),
            None => changed.push(i),
        }
    }
    left.sort_by(|a, b| b.total_cmp(a));
    changed.sort_by(|a, b| functions[*b].3.total_cmp(&functions[*a].3));
    for (i, score) in changed.into_iter().zip(left) {
        out[i] = Some(score);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, body: &str) -> std::path::PathBuf {
        let path = dir.join("baseline.json");
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn keys_on_identity_not_line_number() {
        let dir = std::env::temp_dir().join("crap-baseline-unit");
        std::fs::create_dir_all(&dir).unwrap();
        let path = write(
            &dir,
            r#"{"v":1,"findings":[
                {"file":"src/a.rs","line":90,"name":"run","scope":"impl A","cc":12,"cov":0.0,"crap":156.0,"sev":"crit"},
                {"file":"src/b.rs","line":1,"name":"plain","crap":2.0}
            ]}"#,
        );
        let baseline = Baseline::load(&path).unwrap();
        assert_eq!(
            baseline.before(&[
                ("src/a.rs", Some("impl A"), "run", 200.0),
                ("src/b.rs", None, "plain", 2.0),
                ("src/a.rs", None, "run", 156.0),
                ("src/a.rs", Some("impl A"), "other", 156.0),
            ]),
            [Some(156.0), Some(2.0), None, None]
        );
    }

    #[test]
    fn functions_sharing_a_name_are_told_apart() {
        let key = ("a.rs".to_string(), None, "from".to_string());
        let baseline = Baseline {
            scores: HashMap::from([(key, vec![72.0, 42.0])]),
            diff_filtered: false,
        };
        let before = |scores: &[f64]| {
            let functions: Vec<_> = scores.iter().map(|s| ("a.rs", None, "from", *s)).collect();
            baseline.before(&functions)
        };
        assert_eq!(before(&[42.0, 72.0]), [Some(42.0), Some(72.0)]);
        // one got worse: only that one has a different score to explain
        assert_eq!(before(&[90.0, 72.0]), [Some(42.0), Some(72.0)]);
        // a third appeared
        assert_eq!(before(&[72.0, 90.0, 42.0]), [Some(72.0), None, Some(42.0)]);
    }

    #[test]
    fn only_output_limits_make_a_report_truncated() {
        let dir = std::env::temp_dir().join("crap-baseline-limits");
        std::fs::create_dir_all(&dir).unwrap();
        let path = write(
            &dir,
            r#"{"findings":[],"dropped":{"below_threshold":9,"not_shown":0}}"#,
        );
        assert!(Baseline::load(&path).is_ok());

        for (count, expected) in [(1, "1 finding"), (2, "2 findings")] {
            let report = serde_json::json!({"findings": [], "dropped": {"not_shown": count}});
            let path = write(&dir, &report.to_string());
            let error = Baseline::load(&path).err().expect("truncated report");
            assert_eq!(
                error,
                format!(
                    "baseline {} omitted {expected}; regenerate with --max-tokens 0 and a larger --top",
                    path.display()
                )
            );
        }
    }

    #[test]
    fn a_report_that_is_not_a_report_is_an_error() {
        let dir = std::env::temp_dir().join("crap-baseline-bad");
        std::fs::create_dir_all(&dir).unwrap();
        let path = write(&dir, "not json");
        assert!(Baseline::load(&path).is_err());
        assert!(Baseline::load(&dir.join("missing.json")).is_err());
    }
}
