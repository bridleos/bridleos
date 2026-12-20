# BridleOS

**An adaptive, plugin-first foundation that reshapes itself to fit your work, not the other way around.**

BridleOS is built around a small, offline-first Rust core that everything else plugs into. It adapts to each project and to the way you work, instead of steering you into one workflow, one interface, or one vendor's cloud.

> **Early development.** Expect breaking changes. Capabilities are checked when a plugin loads, but plugins are not sandboxed: only run plugins you trust.

## Core Pillars

- **Plugin-First Microkernel**: Inspired by Cordis, BridleOS models projects and capabilities as hierarchical contexts and fibers, with explicit dependency injection and deterministic cleanup.
- **Shared sessions**: The command line, terminal inspector and local web gateway can use one running project.
- **Approval and recovery**: Unsandboxed plugins require approval for the exact bundle. The launcher can recover without loading project code.
- **All These Things as Plugins**: Models, tools, interfaces, and integrations belong in plugins, so each one can be added, swapped, or left out. The core stays small and works offline.

## Packages

| Registry | Package | Status |
|---|---|---|
| crates.io | [`bridleos`](https://crates.io/crates/bridleos) | Entry point; currently re-exports the core |
| crates.io | [`bridleos-core`](https://crates.io/crates/bridleos-core) | Microkernel primitives, imported as `bridle_core` |
| npm | `@bridleos/*` | Reserved for JavaScript packages; none published yet |

The daemon, command line, and terminal UI are built from this repository for now.

## Try It

You need a recent stable Rust toolchain. The sample plugins also need Python 3.

```bash
git clone https://github.com/bridleos/bridleos.git
cd bridleos
cargo install --path crates/bridled      # daemon
cargo install --path crates/bridle       # `bridleos` command
cargo install --path crates/bridle-tui   # terminal UI

bridleos init ~/my-project               # set up a project and start the daemon
cd ~/my-project
bridleos                                 # attach using your configured surfaces
bridleos --surface tui-chat              # chat and terminal inspector for this launch
bridleos --headless                      # print a JSON snapshot, no interactive client
bridleos --safe                          # list personal preferences and failure history
bridleos ui --path ~/my-project --open   # or open the browser view
bridleos --help
```

In an initialized directory, bare `bridleos` attaches without restarting the project. In a pipeline it prints JSON. In a terminal the selection order is `--surface`, personal preference, project `default_surface`, then the bundled terminal client and (with a display) web client. Web requires an approved `api.service` provider. Use `--surface cli` for a snapshot. Explicit `mount` replaces the session and stops its tasks.

Use `bridleos --safe disable ID` to skip a broken client, `--safe restore` to prefer the built-in CLI, or `--safe reset` to clear personal surface settings and failure history. These operations don't start a daemon or change project files. Sample plugins are in [`plugins/`](plugins).

### Using both interfaces

The [terminal client](plugins/tui-chat) shares session messages and run status. Press Ctrl-P for commands, Esc for inspection, or Ctrl-C to detach. Try `layout preview sidebar` in the palette, then `layout apply` or `layout discard`.

In a fresh music project with `charts/*.txt`, run `bridleos` in a graphical desktop terminal. Choose `stage`, review the [local plugin bundle](plugins/adaptation-planner) and type `yes` only if you trust it. Open a chart in the [Songbook editor](plugins/songbook-web) and type **Put a Stage preview button here so I can do that at rehearsal** in chat. Review the proposed change and type `/apply` or `/deny`.

The button previews the selected chart in dark mode, including unsaved edits. It works offline after restart. Use `/undo` then `/apply` to remove it. The editor keeps local plaintext recovery copies, not changes to your chart files. Wait for the draft revision before closing. The local planner handles this specific request without a model. [Claude Code](plugins/agent-claude-code) is optional and asks separately before sending a request.

Ask **Can you transpose chords?** in chat or run `bridleos tool transpose` to [review a local tool](plugins/tool-transpose). The Linux verifier needs Bubblewrap and Python 3. Chat cannot grant executable trust.

### Local learning and privacy

If you repeatedly request a dark preview across sessions, the terminal may suggest adding the button. Type `/reflect` to review the change. `/deny` remembers your decision across restarts. `/reconsider` clears that decision without installing anything.

The [headless developer example](plugins/api-health) uses the same review flow for a local API health check. Attach the terminal later to review a shortcut. Accepting it neither schedules checks nor grants network access.

BridleOS records project activity locally by default, including which actions succeeded and which changes you accepted or undid. These observations do not grant permissions. The [local learning guide](plugins/learning-local) explains how to inspect, correct, pause or delete them through the daemon. Deleting learning history leaves operational records, exported files and editor recovery copies intact.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
