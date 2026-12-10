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

## Current Status

**Phase 1 (Complete):**
- [x] Cargo workspace & [`bridle-core`](crates/bridle-core) microkernel (`Context`, `Fiber`, `Disposer`, `ServiceRegistry`, `EventBus`, `PolicyGate`, and `Classifier` trait seam)
- [x] [`bridle-store`](crates/bridle-store) (`libSQL` global & project persistence, capability grants, plugin snapshots, KV, audit log, turns)
- [x] [`bridle-plugin`](crates/bridle-plugin) (TOML manifests, `rpc-stdio` runtime, blue/green hot-reload & rollback, `scaffold`/`validate`/`contract` authoring primitives)
- [x] [`bridle-rpc`](crates/bridle-rpc), [`bridled`](crates/bridled) headless daemon, and [`bridle`](crates/bridle) thin CLI (with `bridle init` project detection & daemon auto-start)
- [x] Reference [`song-to-html`](plugins/song-to-html) plugin (plain-text chords/lyrics → standalone HTML)

**Phase 2 (Complete):**
- [x] Vector embeddings (`F32_BLOB(64)`), FTS5 full-text search, and compacted session synopses in [`bridle-store`](crates/bridle-store)
- [x] [`bridle-intel`](crates/bridle-intel) (offline `LocalHashEmbedder`, `ModelRouter`, turn compactor, and TypeSafe Jev `Classifier` online upgrade with automatic local fallback)
- [x] `mcp-stdio` MCP adapter plugin runtime & `ProcessSupervisor` (LIFO-disposed background dev servers/engines) in [`bridle-plugin`](crates/bridle-plugin)

**Next (Phase 3):**
- [ ] TUI client & lightweight Tauri desktop GUI rendering declarative plugin panels and HTML previews
- [ ] Cactus Whistle local voice-input client plugin

### Quickstart

```bash
# Run all unit & end-to-end tests (16 tests, offline)
cargo test

# Initialize any folder (auto-detects music/web-api/godot/blank & auto-starts bridled)
cargo run -p bridle -- init /path/to/project

# Run a plugin command, compact turns into libSQL vector memory, and search
cargo run -p bridle -- run song.render --args '{"file": "sunrise.txt", "theme": "dark"}' --path /path/to/project
cargo run -p bridle -- memory compact --path /path/to/project
cargo run -p bridle -- memory search "sunrise chords" --path /path/to/project

# Classify & route tasks (offline baseline; set TYPESAFE_API_KEY for Jev upgrade)
cargo run -p bridle -- route "transpose these guitar chords"

# Supervise background dev servers / engines tied to the project lifecycle
cargo run -p bridle -- process start dev cargo watch -x run --path /path/to/project
cargo run -p bridle -- process list --path /path/to/project
```

---

## Documentation

- **Vision & Philosophy**
  - [Original Vision & Notes](docs/vision.md) — Examples, adaptive goals, and motivation
  - [The Problem](docs/0.md) · [The Answer](docs/1.md) · [The Solution](docs/2.md) · [The Details](docs/3.md) — Foundational principles
- **Architecture & Roadmap**
  - [Architectural Review & Direction](docs/gemini.md) — Trade-offs, runtime choices, and phased roadmap
  - [Phase 1 Specification](docs/phase-1-spec.md) — Microkernel primitives, capability tiers, manifests, IPC protocol, and `libSQL` schema
