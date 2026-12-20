//! Transport-independent MCP server session. The provider supplies discovery;
//! callers supply a fixed grant and a scoped handler, never a daemon dispatcher.
use serde_json::{Value, json};

pub struct McpSession {
    server: Value,
    tools: Vec<Value>,
    initialized: bool,
}

impl McpSession {
    /// Project the approved catalog onto a particular grant. Missing, duplicate
    /// or open-ended schemas cannot silently change what a tool accepts.
    pub fn new(catalog: Value, allowed: &[String]) -> Option<Self> {
        let mut tools = Vec::new();
        let definitions = catalog["tools"].as_array()?;
        for name in allowed {
            let mut found = definitions.iter().filter(|t| t["name"] == *name);
            let tool = found.next()?;
            let schema = &tool["inputSchema"];
            if found.next().is_some()
                || schema["type"] != "object"
                || schema["additionalProperties"] != false
                || crate::validate_schema_definition(schema).is_err()
            {
                return None;
            }
            tools.push(tool.clone());
        }
        let server = catalog["server"].clone();
        if server["capabilities"] != json!({"tools":{}}) || !server["protocolVersion"].is_string() {
            return None;
        }
        Some(Self {
            server,
            tools,
            initialized: false,
        })
    }

    pub async fn reply(
        &mut self,
        request: Value,
        invoke: impl AsyncFnOnce(&str, Value) -> Result<Value, &'static str>,
    ) -> Option<Value> {
        let id = &request["id"];
        if request["jsonrpc"] != "2.0" || (!id.is_string() && !id.is_i64()) {
            return None; // Notifications never invoke a tool.
        }
        let params = &request["params"];
        let result = match request["method"].as_str() {
            Some("initialize") if !self.initialized => {
                self.initialized = true;
                Ok(self.server.clone())
            }
            Some("ping") => Ok(json!({})),
            Some("tools/list") if self.initialized => Ok(json!({"tools":self.tools})),
            Some("tools/call") if self.initialized => {
                let name = params["name"].as_str().unwrap_or_default();
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let permitted = params.as_object().is_some_and(|o| {
                    o.keys()
                        .all(|k| matches!(k.as_str(), "name" | "arguments" | "_meta"))
                }) && self.tools.iter().any(|t| {
                    t["name"] == name
                        && crate::validate_json_schema(&t["inputSchema"], &args).is_ok()
                });
                if !permitted {
                    Err("invalid or forbidden tool")
                } else {
                    invoke(name, args)
                        .await
                        .map(|v| json!({"content":[{"type":"text","text":v.to_string()}]}))
                }
            }
            _ => {
                return Some(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unsupported request"}}),
                );
            }
        };
        Some(match result {
            Ok(v) => json!({"jsonrpc":"2.0","id":id,"result":v}),
            Err(message) => {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":message}})
            }
        })
    }
}
