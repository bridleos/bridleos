# Bridle — Phase 1 Specification: Microkernel, Manifests & Plugin Runtime

**Goal:** Build a tight, bulletproof, offline-first Rust daemon (`bridled`) and thin CLI (`bridleos`) with a Cordis-inspired plugin lifecycle, `libSQL` persistence, and consequence-tiered capability gating—validated against a real **non-coding** project (the music text repository).

---

## 1. Phase 1 Scope & Non-Goals

### In Scope (v0.1)
- Headless Rust daemon (`bridled`) listening on a local Unix domain socket.
- Thin CLI client (`bridleos`) that connects to (or lazily starts) `bridled`.
- Cordis-inspired microkernel primitives: hierarchical `Context`, `Fiber`, explicit service `inject`, and reversible `Disposer` teardown.
- `libSQL` persistence split into **global user DB** and **per-project DB** (`.bridle/state.db`), with snapshot/rollback tables and turn/event logging ready for Phase 2.
- Project manifest (`.bridle/bridle.toml`) and Plugin manifest (`plugin.toml`).
- Capability-based permission gate enforcing consequence tiers (auto-apply vs. explicit user approval).
- First plugin runtime: **out-of-process JSON-RPC over stdio** behind a `PluginRuntime` trait (so **WASM / Wasmtime** slots into the exact same trait next without changing the kernel).
- First real plugin: `song-to-html` + basic file/editor command in a music repository.

### Explicitly Deferred (Phases 2–4)
- Vector embeddings, compacted synopses, and smart LLM routing (Phase 2 — schema hooks included now).
- TUI and Tauri desktop GUI clients (Phase 3 — IPC protocol designed for them now).
- Cactus Whistle/Needle fine-tuning and Jev cloud upgrade integration (Phase 2–4 — `Classifier` trait seam defined now).

---

## 2. Rust Cargo Workspace Layout

```text
bridle/
├── Cargo.toml                  # Workspace manifest
├── crates/
│   ├── bridle-core/            # Kernel primitives: Context, Fiber, Disposer, EventBus,
│   │                           # Capability types, and Intelligence/Classifier trait seams
│   ├── bridle-store/           # libSQL global & project DBs, migrations, snapshots, event log
│   ├── bridle-plugin/          # Manifest parsing, policy gate, PluginRuntime trait + stdio runner
│   ├── bridle-rpc/             # Shared JSON-RPC 2.0 protocol types (daemon <-> clients & plugins)
│   ├── bridled/                # Headless daemon binary
│   └── bridle/                 # Thin CLI client binary
└── plugins/
    └── song-to-html/           # Reference Phase 1 plugin (manifest + executable)
```

---

## 3. Cordis-Inspired Microkernel Primitives (`bridle-core`)

Rather than taking on a JS runtime, Bridle implements Cordis's three load-bearing concepts directly in Rust:

1. **Hierarchical `Context`**
   - A `RootContext` owns global services (global DB, event bus, global config).
   - Mounting a project creates a child `ProjectContext` scoped to that directory, owning the project's `libSQL` handle, active plugin fibers, and capability grants.
   - Unmounting a project disposes its entire child fiber tree cleanly.

2. **`Fiber` & Reversible `Disposer`**
   - Every mounted plugin runs inside a `Fiber` with a unique `FiberId`.
   - Any side effect a plugin registers (event subscriptions, commands, background processes, IPC endpoints) registers a `Disposer` closure on its `Fiber`.
   - Hot-reloading or unmounting a plugin executes its `Disposer` stack in reverse order (LIFO), guaranteeing zero leaked listeners or orphan processes.

3. **Explicit Service Injection (`inject`)**
   - Plugins declare required services (e.g., `inject = ["fs", "store"]`).
   - The kernel only transitions a fiber to `Active` once all declared services are available. If a provider fiber reloads, dependent fibers pause and remount automatically.

```rust
// Conceptual kernel trait shape
pub enum FiberState { Pending, Active, Reloading, Disposed, Failed(String) }

pub trait PluginRuntime: Send + Sync {
    async fn start(&self, manifest: &PluginManifest, ctx: &PluginContext) -> Result<PluginHandle>;
    async fn call_command(&self, handle: &PluginHandle, cmd: &str, args: serde_json::Value) -> Result<serde_json::Value>;
    async fn stop(&self, handle: PluginHandle) -> Result<()>;
}
```

---

## 4. Consequence-Tiered Capability Model

Plugin mutations and mounts default to **automatic**, gated strictly by the **consequence tier** of the capabilities requested in `plugin.toml`:

| Tier | Policy | Capabilities |
| :--- | :--- | :--- |
| **Tier 0** | **Auto-apply** (+ instant snapshot/undo) | `ui.view`, `ui.layout`, `command.register`, `events.subscribe` |
| **Tier 1** | **Auto-apply in sandbox** (+ audit log) | `fs.read` (project-scoped), `store.read`, `events.emit` |
| **Tier 2** | **Explicit user approval required** | `fs.write`, `store.write`, `store.schema`, `process.spawn`, `net.outbound`, `fs.outside_project` |

### Enforcement Rules
- **Static check first:** When a plugin is mounted or mutated, the kernel diffs its requested capabilities against the project's `plugin_grants` table in `.bridle/state.db`.
- **Upgrades trigger prompts:** If a plugin mutation only changes Tier 0/1 behavior (e.g., tweaking `song-to-html` CSS or layout), it hot-reloads immediately after snapshotting the previous version. If it adds a Tier 2 capability (e.g., `store.schema` or `fs.write`), the kernel holds the fiber in `PendingApproval` until the user approves via `bridleos plugin approve <id>`.
- **Automatic rollback:** If a hot-reloaded plugin fails its startup health check (`plugin.ping`), the kernel automatically restores the previous snapshot and logs the failure.

---

## 5. Manifest Schemas

### A. Project Manifest (`.bridle/bridle.toml`)
Lives inside each project directory. Tells Bridle the project's shape.

```toml
[project]
name = "my-songs"
default_surface = "cli"           # cli | tui | gui

[intelligence]
mode = "offline-first"            # offline-first | hybrid
classifier = "local"              # local | jev (upgrade)
llm = "local"                     # local | cloud (upgrade)

[[plugins]]
id = "song-to-html"
source = "./.bridle/plugins/song-to-html"
enabled = true

[[plugins]]
id = "editor"
source = "builtin:editor"
enabled = true
```

### B. Plugin Manifest (`plugin.toml`)
Declares identity, runtime, dependencies, capabilities, and exposed surfaces.

```toml
[plugin]
id = "song-to-html"
version = "0.1.0"
description = "Renders plain-text chord/lyric sheets to clean HTML."

[runtime]
kind = "rpc-stdio"                # rpc-stdio | wasm (Phase 1b)
entrypoint = "./bin/song-to-html"
inject = ["fs"]

[capabilities]
allow = [
  "fs.read",
  "command.register",
  "ui.view",
]

[[commands]]
name = "song.render"
description = "Render a song text file to HTML"
args_schema = { file = "string", theme = "string?" }

[[views]]
name = "song.preview"
kind = "html"                     # Consumed by GUI/browser; CLI prints path or raw HTML
```

---

## 6. Daemon ↔ Client IPC Protocol (`bridle-rpc`)

- **Transport:** Unix domain socket at `$XDG_RUNTIME_DIR/bridle.sock` (fallback: `~/.local/state/bridle/bridle.sock`).
- **Framing:** Newline-delimited JSON-RPC 2.0 (simple, inspectable with `socat`, easy to stream notifications).

### Core Methods (v0.1)
| Method | Direction | Purpose |
| :--- | :--- | :--- |
| `daemon.status` | Client → Daemon | Health, uptime, mounted projects, active fibers |
| `project.mount` | Client → Daemon | Load `.bridle/bridle.toml` for a directory, mount plugins |
| `project.unmount` | Client → Daemon | Dispose project fiber tree cleanly |
| `plugin.list` | Client → Daemon | List plugins, fiber states, and granted/pending capabilities |
| `plugin.reload` | Client → Daemon | Snapshot, re-read manifest/code, check capability diff, hot-swap |
| `plugin.approve` | Client → Daemon | Grant pending Tier 2 capabilities for a plugin |
| `plugin.rollback` | Client → Daemon | Restore previous plugin snapshot |
| `command.list` | Client → Daemon | List all registered commands in the active project context |
| `command.run` | Client → Daemon | Execute a plugin command with JSON args |
| `events.subscribe` | Client → Daemon | Stream daemon/plugin notifications (status, approvals, logs) |

---

## 7. Persistence Schema (`libSQL` in `bridle-store`)

Two SQLite/libSQL files keep personal and project state cleanly decoupled:

1. **Global DB** (`~/.local/share/bridle/global.db`)
   - `projects(id, path, name, last_mounted_at)`
   - `preferences(key, value_json, updated_at)`
   - `trusted_plugins(id, source_hash, granted_caps_json)`

2. **Project DB** (`<project>/.bridle/state.db`)
   - `plugin_grants(plugin_id, capability, granted_at, granted_by)`
   - `plugin_snapshots(id, plugin_id, version, manifest_toml, artifact_hash, created_at)`
   - `plugin_kv(plugin_id, key, value_json)` — isolated per-plugin key-value store
   - `audit_log(id, ts, actor, action, plugin_id, detail_json)`
   - `turns(id, ts, input_text, classification_json, command_run, outcome, synopsis)` — foundation for Phase 2 vector embeddings (`F32_BLOB`) and Jev/Needle feedback loops

---

## 8. Intelligence Trait Seams (`bridle-core`)

Even though Phase 1 runs with deterministic defaults, defining the traits now keeps the kernel clean:

```rust
// System 1: Fast, typed classification (Local Needle/rules offline -> Jev online upgrade)
pub trait Classifier: Send + Sync {
    async fn choice(&self, state: &str, question: &str, options: &[&str]) -> Result<ChoiceResult>;
    async fn score(&self, state: &str, question: &str, scale: u8) -> Result<ScoreResult>;
    async fn noul(&self, state: &str, statement: &str) -> Result<f32>; // 0.0..=1.0
}
```

---

## 9. Phase 1 Acceptance Test (The Music Repo)

Phase 1 is complete when the following end-to-end flow works offline:

1. Run `bridleos mount` inside a directory of `.txt` song files with `.bridle/bridle.toml`.
   - `bridled` starts if not running, initializes `.bridle/state.db`, and mounts `song-to-html` automatically (only Tier 0/1 capabilities).
2. Run `bridleos run song.render "my-song.txt"`.
   - Returns rendered HTML (and/or writes preview artifact).
3. Edit `song-to-html` (e.g., tweak HTML template) and run `bridleos plugin reload song-to-html`.
   - Hot-reloads without restarting `bridled`; previous version is snapshotted and `bridleos plugin rollback song-to-html` cleanly reverts it.
4. Add `"fs.write"` to `song-to-html/plugin.toml` and reload.
   - `bridled` holds the plugin in `PendingApproval` until `bridleos plugin approve song-to-html` is run.
5. Run `bridleos unmount`.
   - All plugin fibers dispose cleanly with zero orphan processes.
