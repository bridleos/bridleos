# MCP client (stdio)

Mount this directory as an optional plugin to try a local Python 3 echo server. The client lives in `bridle-plugin`'s `mcp-stdio` runtime; `example.py` is the external process, not a privileged proxy. To use another local server, copy the directory, change `plugin.id`, `runtime.entrypoint` and `runtime.args`, and declare the required capabilities in `[capabilities].allow`. Review the bundle before approving `process.spawn`: the server is **not sandboxed**. The private bundle snapshot does not pin Python, external programs, their dependencies or the environment.

With no `[[commands]]`, initialization, ping and `tools/list` run after approval and before activation. `command.list` shows `mcp:<plugin-id>:<tool>`; use `command.run` with `command` set to `mcp:mcp-client:echo` and `args` set to `{"text":"hello"}` for this example. The server sees `echo`, not the local name. The result is the MCP result envelope. Inputs and successful `structuredContent` with an output schema use Bridle's supported JSON Schema subset (object roots, no `$ref`). Unsupported schemas, duplicate names, nested imports and Bridle server identities fail staging. Tool names are 1–128 ASCII alphanumerics, dots, underscores or hyphens. Explicit command declarations retain their original names and disable discovery.

Imports inherit the reviewed plugin's capabilities. Command and service calls recheck Tier 2 grants. Approval binds the bundle, not the remote catalog: a reload can expose different tools. Discovery is a mount-time snapshot (32 pages, 1,024 tools, 1 MiB per response including notifications); reload to refresh or recover after a cancelled, malformed or timed-out exchange. Treat descriptions as untrusted text. Replacement and disposal retire the previous catalog. `mcp:` is reserved; `PluginManager::mcp_export_candidates` excludes every MCP origin, even legacy declarations. The daemon's run bridge has its own fixed allowlist; never export the full command catalog or treat discovery as permission. Identity checks prevent accidental loops, not malicious relays.

Offline integration test from the repository root:

```sh
cargo test --offline --locked -p bridle-plugin --test mcp_client
```
