//! Only the daemon can supply the one-use MCP stream or authorize an effect.
use anyhow::{Context, Result, ensure};
use codex_protocol::dynamic_tools::{
    DynamicToolCallRequest, DynamicToolFunctionSpec, DynamicToolSpec,
};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;

pub struct Bridge {
    stream: BufReader<UnixStream>,
    next: usize,
}

const NAMES: [(&str, &str); 2] = [
    ("context_current", "context.current"),
    ("song_preview", "song.preview"),
];

impl Bridge {
    pub fn open() -> Result<(Self, Vec<DynamicToolSpec>)> {
        let mut socket = UnixStream::connect("/bridge")?;
        let timeout = Some(std::time::Duration::from_secs(30));
        socket.set_read_timeout(timeout)?;
        socket.set_write_timeout(timeout)?;
        socket.write_all(&std::fs::read("/handshake")?)?;
        let mut bridge = Self {
            stream: BufReader::new(socket),
            next: 0,
        };
        bridge.rpc(1, "initialize", json!({"protocolVersion":"2025-06-18", "capabilities":{},"clientInfo":{"name":"bridle-codex-core","version":"0.1.0"}}))?;
        writeln!(
            bridge.stream.get_mut(),
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}})
        )?;
        let catalog = bridge.rpc(2, "tools/list", json!({}))?;
        let tools = catalog["tools"].as_array().context("catalog")?;
        ensure!(tools.len() == NAMES.len());
        let mut specs = Vec::new();
        for ((alias, name), tool) in NAMES.iter().zip(tools) {
            ensure!(tool["name"] == *name);
            specs.push(DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: alias.to_string(),
                description: tool["description"]
                    .as_str()
                    .context("description")?
                    .to_owned(),
                input_schema: tool["inputSchema"].clone(),
                output_schema: None,
                defer_loading: false,
            }));
        }
        Ok((bridge, specs))
    }

    fn rpc(&mut self, id: usize, method: &str, params: Value) -> Result<Value> {
        writeln!(
            self.stream.get_mut(),
            "{}",
            json!({"jsonrpc":"2.0", "id":id,"method":method,"params":params})
        )?;
        let mut line = String::new();
        (&mut self.stream).take(16384).read_line(&mut line)?;
        ensure!(line.ends_with('\n'));
        let mut reply: Value = serde_json::from_str(&line)?;
        ensure!(reply["jsonrpc"] == "2.0" && reply["id"] == id && reply.get("error").is_none());
        ensure!(reply["result"].is_object() && reply["result"]["isError"] != true);
        Ok(reply["result"].take())
    }

    pub fn call(&mut self, call: &DynamicToolCallRequest) -> Result<String> {
        let (alias, name) = *NAMES.get(self.next).context("unexpected callback")?;
        ensure!(call.namespace.is_none() && call.tool == alias);
        let args = &call.arguments;
        if self.next == 0 {
            ensure!(args == &json!({}));
        } else {
            ensure!(
                matches!(args["theme"].as_str(), Some("dark" | "light"))
                    && args == &json!({"theme":args["theme"]})
            );
        }
        let result = self.rpc(
            3 + self.next,
            "tools/call",
            json!({"name":name,"arguments":args}),
        )?;
        let text = result["content"][0]["text"]
            .as_str()
            .context("tool response")?;
        self.next += 1;
        Ok(text.to_owned())
    }

    pub fn complete(&self) -> bool {
        self.next == NAMES.len()
    }
}
