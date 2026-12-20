# Codex Songbook preview

**Native execution blocked.** `codex exec --help` in 0.178.0 documents read-only shell sandboxing, ephemeral sessions, JSONL and ignoring user configuration and rules. None establishes a native-tool deny-all policy with only Bridle MCP enabled. Read-only is not read isolation. Even a successful `codex login status` via ChatGPT does not satisfy this requirement. The host does not launch Codex, mount its credentials, search PATH, change billing or try another provider.

Install and approve `agent-codex` (`process.spawn` for the local planner), `mcp-server`, host `budget-default` and the Songbook editor and renderer. Its `agent.runner.codex` service exposes `codex.plan` so it can coexist with [Claude Code](../agent-claude-code/README.md). Neither project commands nor planner output supply the provider executable. The [optional router](../agent-router/README.md) excludes adapters without verified scoped tools.

Select a synthetic chart, then use `/codex Show this chart in dark mode`. The TUI reports the policy block and cancels the pending request without asking to send. The same local `agent.start` and `agent.approve` contract as Claude applies with provider `agent-codex` and destination `OpenAI Codex`. Even with exact disclosure consent over RPC the terminal result is `provider_blocked`; inspect `agent.result.error`. Usage and cost are unknown. Local history retains the objective. Never include sensitive text.

The offline integration test links a test-only JSONL peer, not the CLI. It uses a network-isolated bwrap namespace, the shared one-use stdio bridge and a real Chromium editor. It checks ordered selection and preview callbacks, denied calls, the unsaved render, acknowledgement and unchanged file:

```sh
NODE_PATH=$(mise where npm:playwright)/node_modules cargo test --offline --locked -p bridled --lib confined_codex_preview -- --ignored
```

The separate synthetic trial below uses the production policy, never the fixture. It requires specific approval for subscription usage and cannot pass under the current block. Cargo offline mode does not restrict provider traffic.

```sh
BRIDLE_LIVE_CODEX=synthetic-songbook NODE_PATH=$(mise where npm:playwright)/node_modules cargo test --offline --locked -p bridled --test e2e_songbook live_codex -- --ignored --nocapture
```
