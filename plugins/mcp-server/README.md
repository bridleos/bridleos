# Scoped MCP server

The `mcp.server` plugin supplies the initialization result and tool schemas. `bridle_plugin::bridge::McpSession` implements the JSON-RPC exchange and projects discovery and calls onto the same host allowlist. `bridled` binds one session to one run. This is not a general daemon proxy or a listener for independently launched agents.

## Starting a confined run

See the [offline fixture](../../crates/bridled/tests/support/songbook.rs) for approved plugins and the [client](../../crates/bridled/tests/support/offline_agent.py) for a complete exchange. A trusted local client reads `context.current` and passes that client's identity and revision to `agent.start`, for example:

```json
{"path":".","objective":"Show this chart in dark mode","bridge":{"client":"tab-1","revision":17,"ttl_seconds":60,"tools":["context.current","skill.search","skill.read","song.preview"]}}
```

Omitting `bridge` creates no channel. Within a bridge, omitted `tools` selects all six catalog tools, including `project.inspect` and `ui.inspect`. Supply a nonempty subset to narrow it. Lifetime is at most the runner timeout or 300 seconds; `ttl_seconds` (1–300) can shorten it. Approval checks the original target again. A changed selection or edit invalidates the target. Cancellation or expiry closes the channel and invalidates any outstanding editor ticket.

## Adapter contract

The approved `agent.runner` provider receives `runner.plan` with `run_id`, `objective`, `runner_cmd`, `tools`, `timeout_secs` and `max_output_bytes`. It returns only `argv` (nonempty string array) and `resume` (support declaration, not a request to resume). Planning is trusted plugin code, not permission to run a process. Never put credentials in the plan. The host audits argv by digest, executes inside the offline sandbox, and separately inspects the diff and verifies. No provider network or authentication is granted here.

With a bridge, the sandbox supplies a connected duplex **fd 0** for newline-delimited MCP JSON-RPC 2.0 (2025-06-18). Use one client, sequential requests, up to 64 frames of 16 KiB each. Initialize, send `notifications/initialized`, then `tools/list` and `tools/call`. Tool results contain JSON text; rejected calls return JSON-RPC errors. Keep stdout and stderr for normal bounded run output. The sandbox plugin, not the child, authenticates the private connection. No daemon endpoint, web token, draft, reusable grant or verification channel is handed to the runner. The editor itself submits the current draft to the existing renderer and acknowledges installation. Only the revision is returned.
