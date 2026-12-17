use std::path::Path;

use bridle_core::{Capability, CapabilitySet, PolicyDecision, PolicyGate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::Result;
use crate::manager::CompositeRuntime;
use crate::manifest::PluginManifest;
use crate::runtime::PluginRuntime;

/// Structured output from `validate_plugin_dir`, designed so an agent or user
/// gets immediate, actionable diagnostics before swapping a live plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub plugin_id: Option<String>,
    pub version: Option<String>,
    pub requires_approval: Vec<Capability>,
    pub ping_ok: bool,
    pub error: Option<String>,
}

/// Built-in kernel function: scaffold a runnable `rpc-stdio` Python plugin directory.
pub fn scaffold_python_plugin(
    dir: impl AsRef<Path>,
    plugin_id: &str,
    description: &str,
    command_name: &str,
) -> Result<()> {
    let dir = dir.as_ref();
    std::fs::create_dir_all(dir)?;

    let manifest = format!(
        r#"[plugin]
id = "{plugin_id}"
version = "0.1.0"
description = "{description}"

[runtime]
kind = "rpc-stdio"
entrypoint = "python3"
args = ["main.py"]
inject = []

[capabilities]
allow = [
  "command.register",
  "ui.view",
]

[[commands]]
name = "{command_name}"
description = "{description}"
"#
    );

    let script = format!(
        r#"import json
import sys


def handle(req):
    method = req.get("method")
    params = req.get("params") or {{}}

    if method == "plugin.init":
        return {{"ok": True}}
    if method == "plugin.ping":
        return "pong"
    if method == "command.run":
        cmd = params.get("command")
        args = params.get("args") or {{}}
        if cmd == "{command_name}":
            return {{"plugin": "{plugin_id}", "version": "0.1.0", "echo": args}}
        raise ValueError(f"unknown command: {{cmd}}")
    raise ValueError(f"unknown method: {{method}}")


def main():
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        req = json.loads(raw)
        req_id = req.get("id")
        try:
            result = handle(req)
            resp = {{"jsonrpc": "2.0", "id": req_id, "result": result}}
        except Exception as exc:
            resp = {{
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {{"code": -32000, "message": str(exc)}},
            }}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
"#
    );

    std::fs::write(dir.join("plugin.toml"), manifest)?;
    std::fs::write(dir.join("main.py"), script)?;
    Ok(())
}

/// Built-in kernel function: statically parse `plugin.toml`, check `PolicyGate`,
/// and dry-run `plugin.init` + `plugin.ping` in a temporary isolated instance.
pub async fn validate_plugin_dir(
    dir: impl AsRef<Path>,
    granted: &CapabilitySet,
) -> ValidationReport {
    let dir = dir.as_ref();
    let (manifest, _) = match PluginManifest::load_from_dir(dir) {
        Ok(m) => m,
        Err(err) => {
            return ValidationReport {
                valid: false,
                plugin_id: None,
                version: None,
                requires_approval: vec![],
                ping_ok: false,
                error: Some(err.to_string()),
            };
        }
    };

    let requires_approval =
        match PolicyGate::evaluate(&manifest.effective_capabilities(None), granted) {
            PolicyDecision::RequiresApproval { pending } => pending,
            _ => vec![],
        };

    // Never execute unapproved Tier 2 plugin code during dry-run validation.
    if !requires_approval.is_empty() {
        return ValidationReport {
            valid: true,
            plugin_id: Some(manifest.plugin.id),
            version: Some(manifest.plugin.version),
            requires_approval,
            ping_ok: false,
            error: None,
        };
    }

    let runtime = CompositeRuntime::default();
    let instance = match runtime.spawn(&manifest, dir).await {
        Ok(inst) => inst,
        Err(err) => {
            return ValidationReport {
                valid: false,
                plugin_id: Some(manifest.plugin.id),
                version: Some(manifest.plugin.version),
                requires_approval,
                ping_ok: false,
                error: Some(err.to_string()),
            };
        }
    };

    let health = async {
        instance.init().await?;
        instance.ping().await
    }
    .await;

    let _ = instance.shutdown().await;

    match health {
        Ok(()) => ValidationReport {
            valid: true,
            plugin_id: Some(manifest.plugin.id),
            version: Some(manifest.plugin.version),
            requires_approval,
            ping_ok: true,
            error: None,
        },
        Err(err) => ValidationReport {
            valid: false,
            plugin_id: Some(manifest.plugin.id),
            version: Some(manifest.plugin.version),
            requires_approval,
            ping_ok: false,
            error: Some(err.to_string()),
        },
    }
}

/// Machine-readable plugin contract owned by the kernel so agents and tooling
/// never drift out of sync with the actual manifest and JSON-RPC wire protocol.
pub fn plugin_contract() -> Value {
    json!({
        "manifest_file": "plugin.toml",
        "runtimes": ["rpc-stdio", "mcp-stdio", "static-assets", "wasm"],
        "roles": ["project", "host"],
        "privileged_host_services": bridle_core::PRIVILEGED_HOST_SERVICES,
        "wire_protocol": {
            "framing": "newline-delimited JSON-RPC 2.0 over stdin/stdout",
            "required_methods": {
                "plugin.init": "Called once after spawn; return {\"ok\": true}",
                "plugin.ping": "Health check before blue/green swap; return \"pong\" or {\"ok\": true}",
                "command.run": "Execute a declared command; params: {\"command\": string, \"args\": object}"
            }
        },
        "capability_tiers": {
            "tier_0_auto": ["ui.view", "ui.layout", "command.register", "events.subscribe"],
            "tier_1_sandboxed": ["fs.read", "store.read", "events.emit", "net.listen.local"],
            "tier_2_approval_required": [
                "fs.write", "fs.outside_project", "store.write", "store.schema",
                "process.spawn", "net.outbound", "net.listen.any", "service.provide.host"
            ]
        },
        "authoring_rules": [
            "Start from plugin.scaffold or inspect an existing plugin before editing.",
            "Keep plugins stateless; persist state via kernel plugin_kv.",
            "Request the lowest consequence tier needed so UI/read-only updates auto-apply.",
            "Always run validate_plugin_dir before mutating a live plugin."
        ]
    })
}
