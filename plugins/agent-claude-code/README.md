# Claude Code Songbook preview

`agent-claude-code` replaces `runner-cli` as the approved `agent.runner` in a Songbook project. Install and approve it alongside `mcp-server`, the host `budget-default` and the Songbook web and renderer plugins. The planner needs `process.spawn`; approval of the plugin is **not** consent to send a request. No `runner_cmd`, `verify_cmd`, worktree or offline sandbox changes are needed. The host ignores both commands for this provider.

Open the editor, select a chart and type `/claude Show this chart in dark mode` in `tui-chat`. Review the objective and chart name. Type `/send RUN-ID` using the displayed ID, or `/deny`. Use the palette to cancel a running request. An edit or selection change invalidates the target. A preview does not save a draft or change the default theme.

The trusted local daemon RPC is the approval boundary, not available to the web editor. Call `context.current` before `agent.start`; include `provider: "agent-claude-code"` and `bridge` with the captured `client`, `revision` and exactly `tools: ["context.current", "song.preview"]`. The run starts blocked. `agent.approve` needs `path`, `run_id` and a matching `consent` object:

```json
{"destination":"Anthropic Claude","data":["objective","selection metadata","preview status"],"objective":"Show this chart in dark mode","selection":"Dawn.txt"}
```

The objective is recorded locally. Use only non-sensitive objectives and filenames. The native client receives the objective and can ask for the chart filename, dirty flag, revision and preview outcome, not the draft. The daemon verifies the editor's acknowledgement and records the theme and callbacks in `agent.events`; provider prose is discarded. Usage is unknown. `blocked` awaits consent; `provider_blocked` is terminal and requires a new request. Check the `error` field in `agent.result`. Objectives cannot contain `@` file references. Never retry via an API key or another runner.

## Local requirements

Tested on Linux with `/usr/bin/bwrap`, `/usr/bin/python3`, and the native `/usr/lib/claude-code/claude` 2.1.351. Check `claude auth status --text` first. The host trusts this native binary for first-party network access and subscription authentication, not project plugins for provider configuration. The client runs with network access (not a domain firewall), an empty working directory, isolated home and read-only native `$HOME/.claude/.credentials.json`. Sign in or refresh outside Bridle. User configuration, project, daemon socket, hooks, native tools and other MCP servers are not mounted or enabled. A fixed stdio shim connects to a single run-scoped socket. The host caps runs at four turns, 120 seconds and 64 KiB of result output; shorter bridge and project limits apply.

The live test uses a synthetic editor and consumes subscription usage. It requires explicit opt-in in addition to the ignored-test flag:

```sh
BRIDLE_LIVE_CLAUDE=synthetic-songbook NODE_PATH=$(mise where npm:playwright)/node_modules cargo test --offline -p bridled --test e2e_songbook live_claude -- --ignored --nocapture
```