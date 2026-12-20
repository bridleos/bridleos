//! Offline launcher manifest. Unlike project plugins, these clients ship with
//! the host. Selecting one never materializes code or changes local grants.

/// Presentation roles, unrelated to the trust level of a project plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientRole {
    Conversation,
    Application,
    Snapshot,
}

#[derive(Clone, Copy, Debug)]
pub struct ClientPin {
    pub id: &'static str,
    pub version: &'static str,
    pub role: ClientRole,
}

#[derive(Clone, Copy, Debug)]
pub struct Distribution<const N: usize> {
    pub version: &'static str,
    pub surface_api: u32,
    pub clients: [ClientPin; N],
}

/// Ordered defaults. The snapshot is a non-interactive fallback only.
pub const STANDARD: Distribution<3> = Distribution {
    version: env!("CARGO_PKG_VERSION"),
    surface_api: 1,
    clients: [
        ClientPin {
            id: "tui-chat",
            version: env!("CARGO_PKG_VERSION"),
            role: ClientRole::Conversation,
        },
        ClientPin {
            id: "web",
            version: env!("CARGO_PKG_VERSION"),
            role: ClientRole::Application,
        },
        ClientPin {
            id: "cli",
            version: env!("CARGO_PKG_VERSION"),
            role: ClientRole::Snapshot,
        },
    ],
};

impl<const N: usize> Distribution<N> {
    /// Check pins against the compiled launcher, not against project metadata.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != env!("CARGO_PKG_VERSION") {
            return Err(format!("unsupported distribution {}", self.version));
        }
        if self.surface_api != 1 {
            return Err(format!("unsupported surface API {}", self.surface_api));
        }
        for (index, client) in self.clients.iter().enumerate() {
            let role = match client.id {
                "tui-chat" => ClientRole::Conversation,
                "web" => ClientRole::Application,
                "cli" => ClientRole::Snapshot,
                id => return Err(format!("surface '{id}' is not installed")),
            };
            if self.clients[..index]
                .iter()
                .any(|prev| prev.id == client.id)
            {
                return Err(format!("duplicate surface '{}'", client.id));
            }
            if client.role != role {
                return Err(format!("unsupported role for surface '{}'", client.id));
            }
            // Built-in clients are released together with the host.
            if client.version != env!("CARGO_PKG_VERSION") {
                return Err(format!(
                    "surface '{}' requires {}, installed {}",
                    client.id,
                    client.version,
                    env!("CARGO_PKG_VERSION")
                ));
            }
        }
        Ok(())
    }
}

pub fn canonical(id: &str) -> &str {
    match id {
        "tui" => "tui-chat",
        "gui" => "web",
        other => other,
    }
}

/// Resolve one override or the standard defaults. Display detection gates
/// automatic companions only: an explicitly chosen web client can run remotely.
/// A disabled preference is skipped; a disabled invocation fails explicitly.
pub fn resolve_surfaces(
    invocation: Option<&str>,
    personal: Option<&str>,
    project: Option<&str>,
    disabled: &[String],
    display: bool,
) -> Result<Vec<String>, String> {
    STANDARD.validate()?;
    let blocked = |id: &str| disabled.iter().any(|name| canonical(name) == id);
    if let Some(id) = invocation.map(canonical)
        && blocked(id)
    {
        return Err(format!("surface '{id}' is disabled"));
    }
    if let Some(id) = [invocation, personal, project]
        .into_iter()
        .flatten()
        .map(canonical)
        .find(|id| !blocked(id))
    {
        if !STANDARD.clients.iter().any(|client| client.id == id) {
            return Err(format!("unknown surface '{id}'"));
        }
        return Ok(vec![id.into()]);
    }

    let mut ids = Vec::new();
    for client in STANDARD.clients {
        let selected = match client.role {
            ClientRole::Conversation => true,
            ClientRole::Application => display,
            ClientRole::Snapshot => ids.is_empty(),
        };
        if selected && !blocked(client.id) {
            ids.push(client.id.into());
        }
    }
    if ids.is_empty() {
        return Err("no enabled surface".into());
    }
    Ok(ids)
}
