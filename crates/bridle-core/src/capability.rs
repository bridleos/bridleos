use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Trust role of a plugin in a project context.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginRole {
    /// Standard project/domain plugin (default).
    #[default]
    Project,
    /// Privileged host/policy plugin (e.g. `api.service`, `exec.sandbox`, `policy.budget`).
    Host,
}

/// Service names that require a privileged `PluginRole::Host` provider
/// and Tier 2 `Capability::ServiceProvideHost` approval.
pub const PRIVILEGED_HOST_SERVICES: &[&str] = &["api.service", "exec.sandbox", "policy.budget"];

/// Returns `true` if `service_name` is a privileged host/policy service.
pub fn is_privileged_host_service(service_name: &str) -> bool {
    PRIVILEGED_HOST_SERVICES.contains(&service_name)
}

/// Consequence tier governing how plugin mounts and mutations are gated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsequenceTier {
    /// UI/view/command registration: auto-apply with instant snapshot/rollback.
    Tier0Auto,
    /// Read-only / sandboxed project access: auto-apply with audit log.
    Tier1Sandboxed,
    /// High-consequence (writes, schema changes, process spawning, network):
    /// requires explicit user approval.
    Tier2ApprovalRequired,
}

/// Capabilities a plugin can request in `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Capability {
    // Tier 0: UI & surface registration
    #[serde(rename = "ui.view")]
    UiView,
    #[serde(rename = "ui.layout")]
    UiLayout,
    #[serde(rename = "command.register")]
    CommandRegister,
    #[serde(rename = "events.subscribe")]
    EventsSubscribe,

    // Tier 1: Sandboxed read-only / local event emission / loopback listener
    #[serde(rename = "fs.read")]
    FsRead,
    #[serde(rename = "store.read")]
    StoreRead,
    #[serde(rename = "events.emit")]
    EventsEmit,
    #[serde(rename = "net.listen.local")]
    NetListenLocal,

    // Tier 2: High-consequence / side-effecting capabilities
    #[serde(rename = "fs.write")]
    FsWrite,
    #[serde(rename = "fs.outside_project")]
    FsOutsideProject,
    #[serde(rename = "store.write")]
    StoreWrite,
    #[serde(rename = "store.schema")]
    StoreSchema,
    #[serde(rename = "process.spawn")]
    ProcessSpawn,
    #[serde(rename = "net.outbound")]
    NetOutbound,
    #[serde(rename = "net.listen.any")]
    NetListenAny,
    #[serde(rename = "service.provide.host")]
    ServiceProvideHost,
}

impl Capability {
    /// Returns the static consequence tier for this capability.
    pub fn tier(&self) -> ConsequenceTier {
        match self {
            Capability::UiView
            | Capability::UiLayout
            | Capability::CommandRegister
            | Capability::EventsSubscribe => ConsequenceTier::Tier0Auto,

            Capability::FsRead
            | Capability::StoreRead
            | Capability::EventsEmit
            | Capability::NetListenLocal => ConsequenceTier::Tier1Sandboxed,

            Capability::FsWrite
            | Capability::FsOutsideProject
            | Capability::StoreWrite
            | Capability::StoreSchema
            | Capability::ProcessSpawn
            | Capability::NetOutbound
            | Capability::NetListenAny
            | Capability::ServiceProvideHost => ConsequenceTier::Tier2ApprovalRequired,
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Capability::UiView => "ui.view",
            Capability::UiLayout => "ui.layout",
            Capability::CommandRegister => "command.register",
            Capability::EventsSubscribe => "events.subscribe",
            Capability::FsRead => "fs.read",
            Capability::StoreRead => "store.read",
            Capability::EventsEmit => "events.emit",
            Capability::NetListenLocal => "net.listen.local",
            Capability::FsWrite => "fs.write",
            Capability::FsOutsideProject => "fs.outside_project",
            Capability::StoreWrite => "store.write",
            Capability::StoreSchema => "store.schema",
            Capability::ProcessSpawn => "process.spawn",
            Capability::NetOutbound => "net.outbound",
            Capability::NetListenAny => "net.listen.any",
            Capability::ServiceProvideHost => "service.provide.host",
        };
        f.write_str(s)
    }
}

/// An ordered set of capabilities.
pub type CapabilitySet = BTreeSet<Capability>;

/// Outcome of evaluating a plugin's requested capabilities against existing grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// All requested capabilities are Tier 0 or already granted.
    AutoApply,
    /// Includes Tier 1 sandboxed capabilities (no unapproved Tier 2); auto-apply + audit log.
    AutoApplySandboxed { audited: Vec<Capability> },
    /// One or more Tier 2 capabilities have not yet been granted by the user.
    RequiresApproval { pending: Vec<Capability> },
}

/// Evaluates plugin capability requests against previously approved grants.
pub struct PolicyGate;

impl PolicyGate {
    /// Compare `requested` capabilities against `granted` capabilities.
    pub fn evaluate(requested: &CapabilitySet, granted: &CapabilitySet) -> PolicyDecision {
        let mut pending_tier2 = Vec::new();
        let mut audited_tier1 = Vec::new();

        for cap in requested {
            if granted.contains(cap) {
                continue;
            }
            match cap.tier() {
                ConsequenceTier::Tier0Auto => {}
                ConsequenceTier::Tier1Sandboxed => audited_tier1.push(cap.clone()),
                ConsequenceTier::Tier2ApprovalRequired => pending_tier2.push(cap.clone()),
            }
        }

        if !pending_tier2.is_empty() {
            PolicyDecision::RequiresApproval {
                pending: pending_tier2,
            }
        } else if !audited_tier1.is_empty() {
            PolicyDecision::AutoApplySandboxed {
                audited: audited_tier1,
            }
        } else {
            PolicyDecision::AutoApply
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier0_auto_applies() {
        let req = CapabilitySet::from([Capability::UiView, Capability::CommandRegister]);
        let granted = CapabilitySet::new();
        assert_eq!(PolicyGate::evaluate(&req, &granted), PolicyDecision::AutoApply);
    }

    #[test]
    fn tier1_auto_applies_with_audit() {
        let req = CapabilitySet::from([Capability::UiView, Capability::FsRead]);
        let granted = CapabilitySet::new();
        assert_eq!(
            PolicyGate::evaluate(&req, &granted),
            PolicyDecision::AutoApplySandboxed {
                audited: vec![Capability::FsRead]
            }
        );
    }

    #[test]
    fn tier2_requires_approval_until_granted() {
        let req = CapabilitySet::from([
            Capability::FsRead,
            Capability::FsWrite,
            Capability::StoreSchema,
        ]);
        let mut granted = CapabilitySet::new();

        assert_eq!(
            PolicyGate::evaluate(&req, &granted),
            PolicyDecision::RequiresApproval {
                pending: vec![Capability::FsWrite, Capability::StoreSchema]
            }
        );

        granted.insert(Capability::FsWrite);
        granted.insert(Capability::StoreSchema);

        assert_eq!(
            PolicyGate::evaluate(&req, &granted),
            PolicyDecision::AutoApplySandboxed {
                audited: vec![Capability::FsRead]
            }
        );
    }
}
