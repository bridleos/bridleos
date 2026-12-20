# Optional preview routing

Approve `agent-router` (`process.spawn` for the local planner) alongside the desired [Claude](../agent-claude-code/README.md) and/or [Codex](../agent-codex/README.md) plugins. `/claude` and `/codex` explicitly select a provider and never consult this plugin. `/route Show this chart in dark mode` requests a recommendation. The TUI names the actual destination before `/send RUN-ID` or `/deny`.

Use the same trusted `agent.start` RPC and captured `bridge` as an explicit preview. Use `provider: "agent-router"`; optional per-request fields:

```json
{"preference":"agent-claude-code","cost_rank":{"agent-claude-code":2,"agent-codex":1}}
```

Availability means an active approved service, not a valid login. The router filters for the exact two scoped capabilities (`context.current`, `song.preview`), then honors a required preference or rejects it. Otherwise lower operator-supplied unsigned cost ranks win, missing ranks sort last and provider ID breaks ties. Ranks are relative hints, not prices, spending caps or measured usage. Codex is excluded unless the daemon operator explicitly pins the separate [Codex Core helper](../agent-codex/README.md). Authentication is checked separately after consent, never by the router.

`route.preview` receives only candidates, capability lists, ranks and preference. The daemon checks eligibility and preference, records `route` in `run.blocked` and returns it before approval. No route grants permission. Approve the recorded destination exactly as for direct selection. On refusal, changed selection, missing auth or failure, there is no retry or alternate billing path. Start a new request to choose differently.
