# BridleOS

**An adaptive, plugin-first foundation that reshapes itself to fit your work, not the other way around.**

BridleOS is built around a small, offline-first Rust core that everything else plugs into. It adapts to each project and to the way you work, instead of steering you into one workflow, one interface, or one vendor's cloud.

> **Early development.** Expect breaking changes. Capabilities are checked when a plugin loads, but plugins are not sandboxed: only run plugins you trust.

## Core Pillars

- **Plugin-First Microkernel**: Inspired by Cordis, BridleOS models projects and capabilities as hierarchical contexts and fibers, with explicit dependency injection and deterministic cleanup.
- **Context-Shaped Surfaces**: One headless daemon drives whatever interface fits the job: command line, terminal UI, browser, voice, or desktop.
- **Consequence-Tiered Autonomy**: Low-risk adaptations apply automatically and can be rolled back. High-consequence changes require explicit approval.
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
bridle-tui --project ~/my-project        # open the terminal UI
bridleos ui --path ~/my-project --open   # or open the browser view
bridleos --help
```

Sample plugins are in [`plugins/`](plugins).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
