# Codex Songbook preview

Codex is **off by default**. The optional [Core helper](../../adapters/codex-core) embeds Codex 0.178.0 in its own Cargo workspace. It does not run `codex exec`. Each request starts a fresh ephemeral thread with `dynamic_tools_only`, no execution environments, and exactly two functions mapped to `context.current` then `song.preview`. The daemon validates each call and requires the editor's acknowledgement. The operator trusts the helper for authentication and network access; bubblewrap is not a network destination filter. Do not use this path on managed installations.

## Build and test (Arch Linux)

Use a trusted source checkout, Rust 1.100.1, a native Rust/C++ build toolchain, protoc, curl, tar, bubblewrap, Python 3.14 (zstd), Node, Playwright and Chromium. The source fetch and initial dependency download use the network. From the repository root:

```sh
bash adapters/codex-core/fetch.sh
(cd adapters/codex-core && cargo +1.100.1 build --locked && cp target/debug/bridle-codex-core target/native)
cargo build --workspace --offline
NODE_PATH=$(mise where npm:playwright)/node_modules bash adapters/codex-core/test-offline.sh
```

The script builds a **different** binary in `target/debug`. It uses Core's dummy ChatGPT identity, a network-isolated loopback fixture and the real Chromium editor. It checks that shell and patch calls are refused before the ordered preview. It does not test real authentication. Without the script's test variables the library test uses a lightweight JSONL peer instead. Do not use the test build as the native helper.

## Enable for one daemon

Review `adapters/codex-core/target/native` and record its lowercase `sha256sum` as `BRIDLE_CODEX_CORE_SHA256`. Set `BRIDLE_CODEX_CORE` to its absolute path. Start a dedicated daemon before attaching clients:

```sh
target/debug/bridled --codex-core "$BRIDLE_CODEX_CORE" --codex-core-sha256 "$BRIDLE_CODEX_CORE_SHA256"
```

The daemon copies the reviewed bytes into a private temporary directory (allow up to 1 GiB on an executable filesystem). A mismatched digest fails startup. Restart without both flags to disable. The default launcher does not supply these flags. The daemon only supports the default unmanaged `~/.codex/auth.json` ChatGPT login, mounted read-only after consent. Refresh is blocked; renew the login in the native client if needed. No API key, alternate provider or billing fallback. Usage and cost are unknown; account limits and charges may apply.

Install and approve `agent-codex` (`process.spawn` for the local planner), `mcp-server`, host `budget-default` and the Songbook editor and renderer. The `agent.runner.codex` service can coexist with [Claude Code](../agent-claude-code/README.md). Select a synthetic chart, then use `/codex Show this chart in dark mode`. Review the destination and disclosure before `/send RUN-ID` or `/deny`. The RPC contract requires `agent.start` with provider `agent-codex` and `agent.approve` with destination `OpenAI Codex`, the objective, selection, and data categories. Only objective, selection metadata and preview status are intended for disclosure, not chart contents. Local history retains the objective. Never include sensitive text.

Only with specific authorization for a live synthetic trial, export the two variables above and run:

```sh
BRIDLE_LIVE_CODEX=synthetic-songbook NODE_PATH=$(mise where npm:playwright)/node_modules cargo test --offline --locked -p bridled --test e2e_songbook live_codex -- --ignored --exact
```

Cargo offline mode does not block provider traffic. The live path has not been verified with a real account.
