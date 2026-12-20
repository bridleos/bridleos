//! Offline build-time policy. No IO, capabilities or execution callbacks.
use bridle_store::learning::{Evidence, Prediction};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
enum Binding {
    Selection,
    Palette,
}

#[derive(Clone, Copy)]
pub struct Pattern {
    binding: Binding,
    pub label: &'static str,
    pub action: &'static str,
    pub provider: &'static str,
    origin: &'static str,
    intent: &'static str,
    variant: Option<&'static str>,
    description: &'static str,
}

pub const VIEW: Pattern = Pattern {
    binding: Binding::Selection,
    label: "Stage preview",
    action: "song.preview",
    provider: "song-to-html",
    origin: "request",
    intent: "temporary",
    variant: Some("dark"),
    description: "dark previews requested",
};
pub const PALETTE: Pattern = Pattern {
    binding: Binding::Palette,
    label: "Check API",
    action: "api.health",
    provider: "api-health",
    origin: "command",
    intent: "invoke",
    variant: Some("loopback"),
    description: "successful API health checks",
};

pub fn palette_available(commands: &[bridle_plugin::CommandCatalogEntry]) -> bool {
    let mut candidates = commands.iter().filter(|c| c.name == PALETTE.action);
    candidates
        .next()
        .is_some_and(|c| c.plugin_id == PALETTE.provider)
        && candidates.next().is_none()
}

// Never group another provider's same-named command, arguments or old unclassified rows.
pub fn command_variant(
    commands: &[bridle_plugin::CommandCatalogEntry],
    action: &str,
    args: &Value,
) -> Option<&'static str> {
    if action == PALETTE.action
        && args.as_object().is_some_and(|a| a.is_empty())
        && palette_available(commands)
    {
        PALETTE.variant
    } else {
        None
    }
}

#[test]
fn palette_requires_unique_provider_and_empty_arguments() {
    let command = bridle_plugin::CommandCatalogEntry {
        name: PALETTE.action.into(),
        plugin_id: PALETTE.provider.into(),
        description: String::new(),
        input_schema: None,
        output_schema: None,
        required_capabilities: vec![],
    };
    let mut other = command.clone();
    other.plugin_id = "other".into();
    let classify = |catalog: &[bridle_plugin::CommandCatalogEntry], args: Value| {
        command_variant(catalog, PALETTE.action, &args)
    };
    assert_eq!(
        classify(std::slice::from_ref(&command), json!({})),
        Some("loopback")
    );
    assert_eq!(classify(std::slice::from_ref(&other), json!({})), None);
    assert_eq!(
        classify(std::slice::from_ref(&command), json!({"port":9000})),
        None
    );
    assert_eq!(classify(&[command, other], json!({})), None);
}

pub fn reflect(history: &[Evidence], available: bool, label: &str, pattern: Pattern) -> Value {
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
        if e.action == pattern.action
            && e.variant.as_deref() == pattern.variant
            && e.origin == pattern.origin
            && e.intent == pattern.intent
            && e.outcome == "ok"
            && matches!(e.feedback.as_str(), "pending" | "accepted")
        {
            sessions.insert(&e.session);
            requests += 1;
        }
    }
    let mut report = if available && sessions.len() >= 2 {
        let (hint, add) = if matches!(pattern.binding, Binding::Selection) {
            (
                "in one click; /undo to restore",
                json!({"label":label,"action":pattern.action,"binding":"selection","theme":pattern.variant}),
            )
        } else {
            (
                "with Ctrl-G then Enter; undo with /remove-shortcut",
                json!({"label":label,"action":pattern.action,"binding":"palette"}),
            )
        };
        json!({"reason":format!("{requests} {} across {} sessions. Try {label} {hint}.", pattern.description,sessions.len()),"diff":{"add":add}})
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
