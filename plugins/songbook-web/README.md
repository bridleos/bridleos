# Songbook web surface

Use `default_surface = "web"` in `[app]`, set `[surface.web]` to `ui_plugin = "songbook-web"` and `bind = "127.0.0.1:0"`, and install `songbook-web`, `song-to-html` and `api-http-ws` (role `host`). Approve the gateway and renderer through the trusted local client. The [integration fixture](../../crates/bridled/tests/support/songbook.rs) includes a complete manifest.

Put only charts you intend to share with this local editor in `charts/`. Opening it loads up to 128 visible UTF-8 `.txt` files (64 KiB each, 256 KiB total). Subdirectories, links and invalid charts are not loaded. No source files are written. Drafts live in the tab and survive reloads on the same gateway. Copy edits before closing the tab or restarting the gateway.

The local daemon's `context.current` takes a mounted `path`. It returns the last published editor metadata, not a heartbeat or the draft. Stopping the gateway clears the visible context. One editor publishes at a time: a stale tab must reload before taking over. The web token permits only `songbook.open`, `context.publish`, `song.preview`, `preview.pending` and `preview.applied`. The last two let a [scoped MCP run](../mcp-server/README.md) request a one-time preview. Editing, switching songs or reloading restores the renderer default.

Run `cargo test --locked -p bridled --test e2e_songbook`. With Node, Playwright on `NODE_PATH` and Chromium (`CHROMIUM` defaults to `/usr/bin/chromium`), append `-- --include-ignored` to exercise the browser too.
