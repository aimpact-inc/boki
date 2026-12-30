//! What a reviewer has to answer, and nothing that comes close to it.

use serde::Deserialize;
use serde_json::Value;

use crate::tasks::{Finding, Opinion};

/// What the instructions show the reviewer.
pub(super) const FORM: &str = r#"{"verdict": "pass" or "block", "findings": [{"blocking": true or false, "problem": "what is wrong", "evidence": "path:line and what is there", "advice": "what to change"}]}"#;

/// Of the evidence, on its one line. The whole answer is kept in a file.
const EVIDENCE_MAX: usize = 1_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    verdict: String,
    findings: Vec<Found>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Found {
    blocking: bool,
    problem: String,
    evidence: String,
    advice: String,
}

impl Found {
    fn is_whole(&self) -> bool {
        [&self.problem, &self.evidence, &self.advice]
            .iter()
            .all(|words| !words.trim().is_empty())
    }

    fn finding(self) -> Finding {
        let evidence = self.evidence.replace(char::is_control, " ");
        let mut evidence = evidence.split_whitespace().collect::<Vec<_>>().join(" ");
        if evidence.len() > EVIDENCE_MAX {
            evidence.truncate(evidence.floor_char_boundary(EVIDENCE_MAX));
            evidence.push('…');
        }
        Finding {
            problem: self.problem.trim().to_owned(),
            advice: self.advice.trim().to_owned(),
            evidence,
        }
    }
}

/// None: it is not in the form, or says two things at once. The change itself can hold a finished
/// answer, so nobody looks for one inside of other words.
pub(super) fn read(answer: &str) -> Option<Opinion> {
    let answer = answer.trim();
    let fenced = answer.strip_prefix("```").and_then(|it| {
        let it = it.strip_prefix("json").unwrap_or(it);
        it.strip_prefix('\n')?.strip_suffix("```")
    });
    let answer = fenced.unwrap_or(answer);
    // A list of the values without their names would do for a struct.
    let shape: Value = serde_json::from_str(answer).ok()?;
    if !shape.is_object() || !shape["findings"].as_array()?.iter().all(Value::is_object) {
        return None;
    }
    let answer: Answer = serde_json::from_str(answer).ok()?;
    let passes = match answer.verdict.as_str() {
        "pass" => true,
        "block" => false,
        _ => return None,
    };
    if !answer.findings.iter().all(Found::is_whole) {
        return None;
    }
    let (blocking, rest): (Vec<_>, Vec<_>) =
        answer.findings.into_iter().partition(|it| it.blocking);
    let all = |found: Vec<Found>| found.into_iter().map(Found::finding).collect();
    // Whatever it calls itself: something has to change.
    if !blocking.is_empty() {
        return Some(Opinion::Blocks {
            findings: all(blocking),
        });
    }
    passes.then(|| Opinion::Passes { remarks: all(rest) })
}
