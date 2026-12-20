# Offline first-use planner

Run `bridleos` or `bridleos init` in a terminal in a fresh project containing `charts/*.txt`. The launcher shows local markers (including mixed code and chart markers). Type one project goal and press Enter:

- `edit` — Songbook editor, real `song-to-html` renderer and loopback API.
- `stage` — the same workspace plus the local `adaptation-stage` planner and optional Claude Code, MCP and budget adapters. No Claude CLI or model is required for setup. This does not create a button or approve disclosure to a provider.
- `code` or `blank` — no music plugins.

For music, inspect each plugin's version, bundle SHA-256, services and permissions. Type `yes` and Enter to install and approve those bundles for this project only. Stdio plugins are unsandboxed. Any other answer cancels. A display enables the normal web companion; otherwise the terminal stays usable. `bridleos --surface web` prints the local URL.

The launcher stores the confirmed choice in `[intent]` in `.bridle/bridle.toml`, sources in `.bridle/plugins/`, and pins in `bridle.lock`. Grants stay with the daemon, not in project files. Existing manifests take precedence: no regeneration, repair or renewed grants. Conflicting plugin directories and locks are not replaced. Explicit profiles, `init --no-mount` and pipelines never ask or approve anything; inferred settings are not recorded as confirmed. Bare noninteractive invocation remains attach-only.

The standard distribution compiles `planner.rs` into the launcher. A distributor can substitute another `Planner` at build time. Its inputs are marker labels, a profile and a local goal choice; its output is a proposal, not an install or grant. The host owns terminal I/O, embedded source catalog, staging, capability checks and daemon RPC. Project code never runs as a setup planner.
