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
    scores: HashMap<Key, f64>,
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
        Ok(Self {
            diff_filtered: document.dropped.unchanged > 0,
            scores: document
                .findings
                .into_iter()
                .map(|f| ((f.file, f.scope, f.name), f.crap))
                .collect(),
        })
    }

    /// The score this function had in the baseline, keyed on identity rather
    /// than line number so edits elsewhere cannot fake a regression.
    pub fn before(&self, file: &str, scope: Option<&str>, name: &str) -> Option<f64> {
        self.scores
            .get(&(
                file.to_string(),
                scope.map(str::to_string),
                name.to_string(),
            ))
            .copied()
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
            baseline.before("src/a.rs", Some("impl A"), "run"),
            Some(156.0)
        );
        assert_eq!(baseline.before("src/b.rs", None, "plain"), Some(2.0));
        assert_eq!(baseline.before("src/a.rs", None, "run"), None);
        assert_eq!(baseline.before("src/a.rs", Some("impl A"), "other"), None);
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
