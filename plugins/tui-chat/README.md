# tui-chat

`bridleos --surface tui-chat` opens the terminal client. When approved, the local [Songbook planner](../songbook-web/README.md) receives ordinary chat requests and can propose a Stage preview button. Review the change before typing `/apply` or `/deny`. Use `/undo` to review removal. Unhandled chat falls back to an offline echo. Turns use the daemon's bounded session event history, not permanent storage. Ctrl-C detaches. Esc opens the inspector; `i` returns to chat.

With [Claude Code](../agent-claude-code/README.md) explicitly installed and approved, `/claude Show this chart in dark mode` requests a one-time Songbook preview. Review the disclosure prompt and type `/send RUN-ID` or `/deny`. This is a recorded agent run, not an offline chat turn.

Ctrl-P shows the palette. Type `cancel` to cancel the displayed target, `cancel RUN_ID` to select a run, or a catalog command followed by optional JSON. Use `layout inspect`, `layout preview sidebar` (or `bottom`), then `layout apply` or `layout discard`. `layout undo` restores the last saved position. The personal settings file is `$XDG_CONFIG_HOME/bridle/tui-chat.json` (default `~/.config/bridle/tui-chat.json`). Use `layout reload` to pick up another client's changes without losing your draft. If the file is malformed, move it aside before reloading.

## Installed replacements

The launcher embeds `surface.json` and retains that sibling binary as fallback. A trusted installer can place a second compatible manifest at `tui-chat.surface.json` **beside bridleos**, naming a distinct installed `bridle-*` executable. Install regular files owned by the install directory owner; do not grant group or world write access. This is trusted local code with the user's authority, not a sandbox or a project installation mechanism. Remove the sidecar to revert. Replacement takes effect on next launch only; it never displaces a live editor or transfers an unsent draft.

`--version` must print `<executable> <version>`. The launcher supplies `--socket`, `--project`, `--session` and, for replacements, `--handoff`. Use stdin/stdout for the terminal and the daemon socket for RPC. On handoff, fd 2 is reserved for a private Unix stream. Attach, check session identity, load personal layout and transcript, render, then send `READY <session>\n` and wait for `GO\n` before reading input. Do not write settings during startup. Start within three seconds. A failed handshake or unsuccessful exit restores the terminal and starts the bundled client; `bridleos --safe` lists the failure. Exit zero to detach.
