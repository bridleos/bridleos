# Bridle — Architectural Review & Feedback

*Review of [`README.md`](../README.md) and [`docs/0.md`](./0.md)–[`docs/3.md`](./3.md).*

---

## 1. Overall Impression

Bridle has a genuinely compelling thesis. Most modern AI harnesses are **provider-centric**: they wrap a chat loop around a coding workflow and funnel the user toward a single model API. Bridle flips that around into a **context-centric, user-centric** system where the application reshapes itself to fit the work—whether that work is managing a repository of songs, hacking on a web API, or driving Godot.

The philosophical notes in `docs/0.md`–`docs/3.md` aren't just flavor; they actually map directly to solid engineering principles:

- **Control as a tool (`docs/0.md`)**: Making the *control plane* itself inspectable, composable, and malleable—rather than hiding it behind a rigid product UI.
- **Decomposition (`docs/2.md`)**: Keeping the kernel, state, intelligence, and UI strictly decoupled so they don't grow into an unmaintainable monolith.
- **Harmony over force (`docs/3.md`)**: Adapting to the user's rhythm and modality (CLI, TUI, GUI, voice) instead of forcing every task into a chat box.

The name **Bridle** fits this well: subtle, responsive guidance rather than brute force.

---

## 2. What's Strong in the Current Outline

### Daemon + `libSQL` + Plugins
This is the single best architectural call in the outline.
- A **long-lived local daemon** decouples background work (dev servers, file watchers, voice capture, indexing, Godot IPC, model routing) from whatever interface you happen to have open.
- **`libSQL`** is a great fit for local-first state: in a single embedded database file you get relational tables, FTS5 full-text search, and native vector embeddings (`F32_BLOB` / `vector_top_k`) without standing up a separate vector DB.
- Keeping **global user state** (preferences, voice profile, cross-project habits) separate from **project-local state** (`.bridle/` database, active plugins, project memory) will keep contexts clean and portable.

### Cordis-Style Microkernel
Drawing inspiration from Cordis (scoped fibers, explicit service `inject`, and reversible `dispose` effects) is the right mental model for an adaptive system. If Bridle is going to load, unload, and hot-swap plugins per project—or let an agent scaffold new plugins on the fly—**clean teardown and dependency tracking** are non-negotiable. Without reversible effects, hot-mutating plugins will quickly leak listeners, processes, and state.

### Edge-First Adaptive Intelligence (Cactus Whistle & Needle)
Pairing tiny, locally fine-tuned models with a smart router is a standout idea:
- **Cactus Whistle** for low-latency, private, on-device voice transcription that adapts to your vocabulary.
- **Cactus Needle** for fast, grammar-constrained local tool calling/routing—using **confidence gating** so high-confidence routine actions execute locally in milliseconds while ambiguous or complex tasks escalate to a heavier local or cloud model.
- Learning user habits in small adapters rather than accumulating hundreds of brittle `if/else` rules directly aligns with the "adaptive" goal.

### Strong Litmus-Test Examples
The three example projects (music text repo, web API, Godot game) are a great validation suite because they force the architecture to stay general:
1. **Music repo** → non-code domain, custom preview/rendering (song-to-HTML), text editing.
2. **Web API** → traditional coding harness + process/dev-server supervision.
3. **Godot project** → external GUI engine IPC, plugin installation, multimodal asset generation (SFX/images).

If your core abstractions cleanly handle all three without special-casing them in the kernel, the architecture is right.

---

## 3. Key Risks & Architectural Tensions

### 1. Live Plugin Mutation vs. Stability & Security
> *"adapting to the user's needs... by adding or mutating plugins as needed"*

This is the highest-leverage feature and the biggest footgun. If the system can generate or mutate its own plugins at runtime, a bad edit can crash the daemon, corrupt state, or execute unintended commands.

**Recommendations:**
- Draw a hard line between three tiers:
  1. **Immutable Microkernel**: Plugin lifecycle, IPC, permissions, persistence. Never self-modified.
  2. **Core / Vetted Plugins**: Installed from known sources (or your own repo), versioned.
  3. **Project / Adaptive Plugins**: Generated or mutated per project, running with explicit capability grants (filesystem scope, process spawning, network access) and automatic **snapshot + rollback** if a hot-reload fails health checks.
- Consider process/worker isolation (or WASM/sandboxed workers) for untrusted or freshly generated plugins, while keeping trusted core plugins in-process for speed.

### 2. The Multi-Surface UI Problem (CLI vs. TUI vs. GUI)
Supporting CLI, TUI, and full desktop GUI is notoriously difficult if plugins own raw UI code (e.g., a React component won't render in a terminal, and a Bubble Tea widget won't render in a desktop window).

**Recommendations:**
- **Treat every frontend as a thin client of the daemon**, communicating over a local socket/RPC (Unix socket + JSON-RPC or WebSocket).
- **Split plugin capabilities into two layers**:
  - **Semantic / Headless Layer (universal)**: Commands, tools, events, structured data views, forms, and status streams. CLI, TUI, and GUI can all render these natively.
  - **Rich Surface Layer (optional, GUI-only)**: For things like a live Song-to-HTML preview, audio waveform, or Godot viewport, allow plugins to expose a local web/HTML view or declarative panel that a GUI shell can mount.
- **Shell choice (`Tauri` vs. `Electron` vs. `Eel` vs. Daemon-first)**:
  - **Recommended**: **Daemon-first + optional Tauri GUI client** (plus CLI and TUI clients). Tauri stays lightweight, uses the system webview, and doesn't force the daemon to live inside a browser runtime.
  - **Avoid Eel** (too coupled to Python + local Chrome hacks) and **avoid Electron** unless you specifically need Node + Chromium bundled everywhere—it runs counter to a lean, headless-first microkernel.

### 3. Fine-Tuning Cold Start, Drift, and Feedback Loops
Periodically fine-tuning a local tool-runner (like Needle) on usage history is exciting, but two failure modes show up quickly in practice:
- **Cold start**: On day 1, there is no personal dataset. You need a clean graduation path:
  - *Stage 1*: Deterministic shortcuts + prompt/RAG routing.
  - *Stage 2*: Log structured `(context, intent, tool_call, outcome)` traces in `libSQL`.
  - *Stage 3*: Shadow-mode local model predictions (evaluate agreement before trusting).
  - *Stage 4*: Periodic LoRA fine-tuning on curated, high-signal traces.
- **Reinforcing mistakes**: Raw interaction logs contain typos, abandoned paths, and bad model calls. Capture **implicit and explicit feedback signals** (accepted vs. undone, edited before run, thumbs up/down) and version your LoRA adapters so you can roll back if a training run degrades behavior.

### 4. Don't Reinvent Ecosystem Integrations
If every tool (Git, LSP, Godot, audio gen, LLM providers) requires a bespoke Bridle plugin from scratch, momentum will stall.
- Build **bridge plugins** early for open standards:
  - **MCP (Model Context Protocol)** adapter → instant access to existing tool servers.
  - **LSP** adapter → code intelligence in any language.
  - **CLI/Shell wrapper** → turn any local binary into a typed Bridle tool via a small manifest.
- Reserve native Cordis-style plugins for things that genuinely need deep lifecycle hooks, event-bus reactivity, or custom UI panels.

### 5. Scope Creep ("Everything App" Trap)
The outline spans a microkernel, a multi-modal UI system, a local ML training pipeline, a smart model router, vector memory, and domain tooling for music, web dev, and game dev. Trying to build all of those simultaneously is a classic trap. The kernel needs to be tiny and boring so the plugins can be interesting.

---

## 4. Proposed High-Level Architecture

```text
┌─────────────────────────────────────────────────────────────┐
│                   Thin Clients (Swappable)                  │
│   CLI (`bridle`)  │  TUI  │  Desktop GUI (Tauri)  │  Voice  │
└─────────────────────────────┬───────────────────────────────┘
                              │ Local IPC (Unix Socket / WS)
┌─────────────────────────────▼───────────────────────────────┐
│                    Bridle Daemon (Kernel)                   │
│  • Project Context Manager (detect & mount `.bridle/`)      │
│  • Plugin Lifecycle & DI (Cordis-style fibers & disposers)  │
│  • Event Bus & Capability / Permission Gate                 │
│  • Process Supervisor (dev servers, engines, watchers)      │
├─────────────────────────────┬───────────────────────────────┤
│     Persistence (libSQL)    │      Intelligence Layer       │
│  • Global DB (user profile) │  • Tier 0: Deterministic      │
│  • Project DB (state, FTS5, │  • Tier 1: Local Edge (Cactus │
│    vector embeddings,       │    Whistle + Needle + Gate)   │
│    compacted synopses)      │  • Tier 2: Smart Model Router │
│                             │    (Local LLMs / Cloud APIs)  │
├─────────────────────────────┴───────────────────────────────┤
│                         Plugin Layer                        │
│  • Core Bridges: MCP, LSP, Shell/Process, Editor, FS        │
│  • Domain Plugins: Music/Song-to-HTML, Web Dev, Godot, etc. │
└─────────────────────────────────────────────────────────────┘
```

### Project Activation Model
When you enter a directory (or open a workspace), Bridle reads a lightweight project manifest (e.g., `.bridle/config.toml` or `bridle.yaml`) that declares:
- Which **plugins** to mount for this project.
- Preferred **interface mode** (CLI, TUI, GUI panels).
- Project-specific **model routing** overrides and **capability permissions**.
- Path to the project's local `libSQL` memory/index.

---

## 5. Suggested Phased Roadmap

To keep scope tight while proving the vision early:

1. **Phase 1 — The Minimal Kernel + One Non-Coding Project**
   - Build the headless daemon, `libSQL` store, and Cordis-style plugin loader (mount, inject, hot-reload, dispose).
   - Build a simple CLI client.
   - **First real target: the Music repository** (song-to-HTML plugin + file/editor actions). Starting with a *non-coding* project immediately proves Bridle is not just another coding harness and forces the abstractions to stay general.
2. **Phase 2 — Memory, Routing & Ecosystem Bridges**
   - Add session/turn logging, compacted synopses, and vector + FTS5 retrieval in `libSQL`.
   - Add the smart model router (task classification + user preference profiles).
   - Add an MCP adapter plugin and process supervisor (unlocking the Web API workflow).
3. **Phase 3 — Multi-Surface UI & Voice**
   - Add a TUI client and a lightweight Tauri GUI client that renders declarative plugin panels + HTML preview surfaces.
   - Integrate **Cactus Whistle** as a voice-input client plugin.
4. **Phase 4 — Adaptive Self-Improvement**
   - Collect labeled tool-execution traces and run **Cactus Needle** in shadow mode, then graduate to periodic local LoRA fine-tuning with confidence-gated fallback.
   - Add agent-assisted plugin scaffolding with sandboxed hot-reload and rollback.

---

## 6. Refined Direction (Post-Clarification)

Based on your answers, the architecture sharpens considerably:

### 1. Rust Microkernel + Capability-Sandboxed Plugins
With no attachment to TypeScript and a priority on something **tight and bulletproof**, **Rust** is the strongest choice for the Bridle daemon:
- Single native binary, rock-solid concurrency, and zero-GC latency.
- Native ecosystem alignment with **`libSQL`**, **Tauri** (optional GUI client), and C/C++ FFI bindings for **Cactus Engine** (Whistle/Needle).
- You keep **Cordis's core design** (scoped fibers, explicit dependency injection, reversible `dispose` effects) as a lightweight Rust kernel pattern rather than taking on a Node/JS runtime.
- **Plugin Runtime**: Combine **WASM Component Model (WIT / Wasmtime)** for fast, capability-sandboxed, hot-swappable plugins with **out-of-process RPC/MCP plugins** for heavy/external integrations (Godot, Python ML scripts, etc.). Bonus: plugins can be written in any language that compiles to WASM or speaks JSON-RPC.

### 2. "System 1" Classification via TypeSafe's Jev (with Local Fallback)
TypeSafe AI's **Jev** (`Choice`, `Score`, `Noul` primitives with calibrated probabilities) is a remarkably clean fit for Bridle's fast decision layer—it solves three problems with one abstraction:
- **Task & Model Routing (`Choice`)**: Classify incoming turns/tasks and route to the right plugin or model with calibrated confidence.
- **Session Tagging & Compaction (`Choice` / `Score`)**: Tag historical turns and score salience/novelty before compacting synopses into `libSQL`.
- **Mutation Risk Triage (`Noul` / `Score`)**: Help gate automated plugin changes by estimating risk/blast radius alongside static capability checks.

Because Bridle is **offline-first with cloud as an upgrade**, model this behind a kernel **`Classifier` trait**:
- *Offline / Local baseline*: Deterministic rules + Cactus Needle / local small classifier.
- *Online upgrade*: Jev API for calibrated System 1 decisions.

### 3. Consequence-Tiered Plugin Mutation Policy
Defaulting to automatic mutation while gating on consequence maps cleanly to **static capability tiers** (enforced by the kernel, not just the LLM):
- **Auto-apply (with instant undo/snapshot)**: UI layout/theme tweaks, read-only panels, preview renderers (e.g., Song-to-HTML), keybindings.
- **Auto-apply in sandbox + audit log**: Read-only project tools, local indexing/search plugins.
- **Explicit user permission required**: Database/storage plugin changes, filesystem write/delete outside scratch space, external network/credentials, or privileged process execution.

### 4. Offline-First with Cloud "Upgrades"
Every intelligence capability in the kernel should expose a single interface with a guaranteed local fallback:
- **Speech**: Cactus Whistle (local) → optional cloud STT.
- **System 1 Classification / Tool Routing**: Cactus Needle / local classifier → optional Jev upgrade.
- **System 2 Reasoning / Generation**: Local LLM (e.g., llama.cpp / Ollama) → optional frontier cloud LLM upgrade.
- **State & Memory**: Always local-first in `libSQL` (global + per-project).
