# Bridle

**An adaptive, plugin-first application that reshapes itself to fit your work—not the other way around.**

Most AI harnesses are built to funnel you into a single workflow and a single cloud API. **Bridle** flips that model: it is a tight, offline-first Rust microkernel and daemon that adapts to *each project* and *your rhythm*—whether you're rendering plain-text songs to HTML, running a web API dev server, or orchestrating a Godot game project.

---

## Core Pillars

- **Plugin-First Microkernel** — Inspired by Cordis, Bridle models projects and capabilities as hierarchical contexts and fibers with explicit dependency injection and deterministic LIFO cleanup.
- **Context-Shaped Surfaces** — One headless daemon (`bridled`) drives whatever interface fits the job: CLI, TUI, voice, or a lightweight desktop GUI.
- **Consequence-Tiered Autonomy** — Low-risk adaptations (UI views, layouts, read-only tools) apply automatically with instant snapshot/rollback; high-consequence changes (database schemas, file writes, process spawning, network access) require explicit approval.
- **Offline-First, Cloud as an Upgrade** — Built to work locally with `libSQL` and edge models (such as Cactus Whistle & Needle), with cloud models and fast System 1 classifiers (like TypeSafe's Jev) plugged in as optional upgrades.

---

## Crates

Published as [`bridleos`](crates/bridleos) (entry point) and [`bridleos-core`](crates/bridle-core) (kernel, imported as `bridle_core`). The other workspace crates are not published. Licensed under MIT or Apache-2.0. See [CONTRIBUTING.md](CONTRIBUTING.md) to contribute.

---

## Current Status

**Phase 1 (Complete):**
- [x] Cargo workspace & [`bridle-core`](crates/bridle-core) microkernel (`Context`, `Fiber`, `Disposer`, `ServiceRegistry`, `EventBus`, `PolicyGate`, and `Classifier` trait seam)
- [x] [`bridle-store`](crates/bridle-store) (`libSQL` global & project persistence, capability grants, plugin snapshots, KV, audit log, turns)
- [x] [`bridle-plugin`](crates/bridle-plugin) (TOML manifests, `rpc-stdio` runtime, blue/green hot-reload & rollback, `scaffold`/`validate`/`contract` authoring primitives)
- [x] [`bridle-rpc`](crates/bridle-rpc), [`bridled`](crates/bridled) headless daemon, and [`bridleos`](crates/bridle) thin CLI (with `bridleos init` project detection & daemon auto-start)
- [x] Reference [`song-to-html`](plugins/song-to-html) plugin (plain-text chords/lyrics → standalone HTML)

**Phase 2 (Complete):**
- [x] Vector embeddings (`F32_BLOB(64)`), FTS5 full-text search, and compacted session synopses in [`bridle-store`](crates/bridle-store)
- [x] [`bridle-intel`](crates/bridle-intel) (offline `LocalHashEmbedder`, `ModelRouter`, turn compactor, and TypeSafe Jev `Classifier` online upgrade with automatic local fallback)
- [x] `mcp-stdio` MCP adapter plugin runtime & `ProcessSupervisor` (LIFO-disposed background dev servers/engines) in [`bridle-plugin`](crates/bridle-plugin)

**Phase 3 (Complete):**
- [x] [`bridle-tui`](crates/bridle-tui) keyboard-driven TUI thin client (`ratatui` + `crossterm`) for plugins, hot-reload/rollback, processes, and memory search
- [x] [`bridle-surface`](crates/bridle-surface) local HTTP/HTML preview & adaptive workspace server (`bridleos ui --open` for browser or WebView/Tauri)
- [x] [`cactus-whistle`](plugins/cactus-whistle) local voice-input plugin (Cactus Whistle + `pw-record`/`arecord` detection)

**Phase 4 (Complete):**
- [x] Cactus Needle shadow-mode tool prediction, curated feedback traces (`accepted`/`undone`/`corrected`), LoRA adapter registry, and `cactus finetune` JSONL exporter in [`bridle-store`](crates/bridle-store) & [`bridle-intel`](crates/bridle-intel)
- [x] Agent-assisted live plugin mutation loop (`plugin.inspect` → atomic isolated staging `validate` → blue/green `plugin.mutate` with Tier 2 approval gating) in [`bridle-plugin`](crates/bridle-plugin)
- [x] Per-project user rhythm & command habit tracking (`bridleos rhythm`)

### Quickstart

```bash
# Run all unit & end-to-end tests (19 tests, offline)
cargo test

# Install global binaries (`bridled`, `bridleos`, `bridle-tui`) into ~/.cargo/bin
cargo install --path crates/bridled --offline --force
cargo install --path crates/bridle --offline --force
cargo install --path crates/bridle-tui --offline --force

# Initialize any folder (auto-detects music/web-api/godot/blank & auto-starts bridled)
bridleos init ~/Projects/music/oeuvre

# Launch the keyboard-driven TUI or local HTML preview surface
bridle-tui --project ~/Projects/music/oeuvre
bridleos ui --path ~/Projects/music/oeuvre --open

# Run commands, inspect/mutate plugins safely, compact vector memory, and export Needle traces
bridleos run song.render --args '{"file": "sunrise.txt", "theme": "dark"}' --path ~/Projects/music/oeuvre
bridleos plugin inspect song-to-html --path ~/Projects/music/oeuvre
bridleos memory compact --path ~/Projects/music/oeuvre
bridleos memory search "sunrise chords" --path ~/Projects/music/oeuvre
bridleos trace predict "render chords" --path ~/Projects/music/oeuvre
bridleos trace export --path ~/Projects/music/oeuvre
bridleos rhythm --path ~/Projects/music/oeuvre
```

---

## Documentation

- **Vision & Philosophy**
  - [Original Vision & Notes](docs/vision.md) — Examples, adaptive goals, and motivation
  - [The Problem](docs/0.md) · [The Answer](docs/1.md) · [The Solution](docs/2.md) · [The Details](docs/3.md) — Foundational principles
- **Architecture & Roadmap**
  - [Architectural Review & Direction](docs/gemini.md) — Trade-offs, runtime choices, and phased roadmap
  - [Phase 1 Specification](docs/phase-1-spec.md) — Microkernel primitives, capability tiers, manifests, IPC protocol, and `libSQL` schema
