# Local learning policy

`bridled` includes `policy.rs` at build time. Replace this pure policy to change request classification, script recognition or the recency predictor. It does not dispatch tools, inspect files or receive grants. Evidence is observational, never authorization. As with other project state, treat imported or edited databases as untrusted.

Use the local daemon socket with a mounted `path`; these methods are not exported to the editor or run bridge:

- `learning.inspect` → `{enabled, evidence}`. Newest 100 first. Pass the last `id` as exclusive `before` to continue. Inspection still works while disabled.
- `learning.feedback` with integer `id` and `feedback`: `pending`, `accepted`, `rejected`, `corrected` or `undone`. This sets the current assessment, not the execution outcome. `trace.feedback` uses the separate command `trace_id`.
- `learning.configure` with boolean `enabled` pauses or resumes collection for this project. Default on. Disabling preserves prior history for later use. An explicit undo still retracts the corresponding approval without adding an observation while paused.
- `learning.delete` clears the project's observations, tool traces, turns and derived memory synopses, preserving the setting. This is logical deletion, not secure erasure. It does not remove exported files, trained adapters, operational run records (including objectives), editor recovery or controls.

Rows contain `id`, `ts` (Unix seconds), mount `session`, `origin`, `intent`, `action`, optional `variant`, `outcome` (`ok`/`error`), current `feedback`, optional `trace_id` and `subject` (installed revision for controls). `prediction` and `predicted_variant` are scored together in `matched` (null on abstention). The predictor sees only prior rows and origin, not the current action, input or result. Confirmed undo marks the corresponding accepted revision undone. Old traces and turns from before this policy may include arguments and automatic acceptance; use `learning.delete` to clear those too.

For repeated temporary dark previews, require `enabled`, `origin=request`, `intent=temporary`, `action=song.preview`, `variant=dark`, `outcome=ok`, and exclude negative feedback. Group by distinct `session`. Only an editor acknowledgement of a matching explicit objective qualifies, once per grant. `agent` is an unattributed callback; `button` is control reuse. Automatic redraws do not count. `review` records actual confirmations and declines. `runner` reports sandbox execution, not verification; `process` reports spawn only. `temporary.script` recognizes inline interpreter commands, not arbitrary files or nested invocations. `command` uses a catalog name or `unlisted`, never arguments. Success alone is not acceptance.
