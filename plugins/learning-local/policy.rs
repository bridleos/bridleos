//! Offline build-time policy. No IO, capabilities or execution callbacks.
use bridle_store::learning::{Evidence, Prediction};
use serde_json::{Value, json};

pub const LABEL: &str = "Stage preview";
pub fn reflect(history: &[Evidence], available: bool, label: &str) -> Value {
    let mut reuse = 0;
    let mut regressions = 0;
    let mut sessions = std::collections::HashSet::new();
    let mut requests = 0;
    for e in history {
        if e.origin == "button" && e.action == "song.preview" {
            if e.outcome == "ok" && matches!(e.feedback.as_str(), "pending" | "accepted") {
                reuse += 1;
            } else {
                regressions += 1;
            }
        }
        if e.origin == "review"
            && e.action == "control.undo"
            && e.intent == "confirm"
            && e.outcome == "ok"
        {
            regressions += 1;
        }
        if e.action == "song.preview"
            && e.variant.as_deref() == Some("dark")
            && e.origin == "request"
            && e.intent == "temporary"
            && e.outcome == "ok"
            && matches!(e.feedback.as_str(), "pending" | "accepted")
        {
            sessions.insert(&e.session);
            requests += 1;
        }
    }
    let mut report = if available && sessions.len() >= 2 {
        json!({"reason":format!("{requests} dark previews requested across {} sessions. Try {label} in one click; /undo to restore.", sessions.len()),
            "diff":{"add":{"label":label,"action":"song.preview","binding":"selection","theme":"dark"}}})
    } else {
        json!({"diff":{}})
    };
    report["metrics"] = json!({"reuse":reuse,"steps_saved":reuse,"regressions":regressions});
    report
}

/// Conservative attribution. Never infer an explicit request from what an
/// agent chose to execute. Ambiguous objectives stay agent-originated.
pub fn requested_theme(objective: &str) -> Option<&'static str> {
    let normalized = objective
        .trim()
        .trim_end_matches(['.', '!', '?'])
        .to_ascii_lowercase();
    let rest = normalized
        .strip_prefix("show me this chart in ")
        .or_else(|| normalized.strip_prefix("show this chart in "))
        .or_else(|| normalized.strip_prefix("preview this chart in "))?;
    match rest {
        "dark mode" | "dark" => Some("dark"),
        "light mode" | "light" => Some("light"),
        _ => None,
    }
}

/// Classify actual inline interpreter invocations, not files in the tree or
/// arbitrary arguments that look like scripts.
pub fn script(program: &str, args: &[String]) -> Option<&'static str> {
    let program = std::path::Path::new(program).file_name()?.to_str()?;
    let [flag, body, ..] = args else { return None };
    if body.is_empty() {
        return None;
    }
    match (program, flag.as_str()) {
        ("python" | "python3", "-c") => Some("python"),
        ("sh" | "bash" | "dash", "-c") => Some("shell"),
        ("node", "-e" | "--eval") => Some("javascript"),
        _ => None,
    }
}

/// Predict repetition (not acceptance) of an action and variant. Veto
/// explicitly negative feedback, even if execution succeeded.
pub fn predict(history: &[Evidence], origin: &str) -> Option<Prediction> {
    history
        .iter()
        .find(|e| {
            e.origin == origin
                && e.outcome == "ok"
                && matches!(e.feedback.as_str(), "pending" | "accepted")
        })
        .map(|e| Prediction {
            action: e.action.clone(),
            variant: e.variant.clone(),
        })
}
