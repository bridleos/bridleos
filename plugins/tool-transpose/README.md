# Local chord transposition

In an initialized project on Linux, ask “Can you transpose chords?” in chat or run:

```sh
bridleos tool transpose
```

The launcher first checks the live `song.transpose` contract and grants. A configured but inactive provider or conflicting schema stops the search. Otherwise it checks the managed installation and disabled local cache against a distribution digest. On a miss the bundled offline recipe compiles twelve pitch tables into a Python JSON-RPC plugin. The verifier uses `/usr/bin/bwrap` with separate namespaces, a read-only system runtime and no project files, user environment or network. It checks real JSON-RPC replies against independent examples before offering a bundle for review. No model account is involved.

An unreadable configured plugin also stops discovery: restore the source before retrying. Use a merged `/usr` Linux system with unprivileged user namespaces enabled. Verification never falls back to host execution.

Review the code, destination and SHA-256. To decline, do nothing. **Approval runs this exact Python bundle unsandboxed as you** (`process.spawn`), not just with permission to read a chart. Only if you trust it, substitute the displayed digest below:

```sh
bridleos tool transpose --approve SHA256
bridleos tool transpose --args '{"chart":"[G/B]A line", "semitones":2}'
bridleos tool transpose --rollback
```

The command returns `[A/C#]A line` in `chart`. Supply explicit text, not a filename. Normal daemon command history records the arguments. Use bracketed chords with integer shifts from −12 to 12. Nonzero shifts within the octave use sharp spellings, so reversing flats restores pitch, not necessarily spelling. No Songbook selection or source is edited.

The generated command lives on a separate managed mount at `.bridle/generated-transpose`, attached on use, not in the parent app's palette. Its manifest, grants and database are independent. On interruption, repeat the review to resume or roll back. Rollback unmounts only this tool and moves its directory to `.bridle/disabled-generated-transpose` for local reuse. It does not revoke machine trust or erase history. Re-enabling through the launcher still requires explicit approval.

Bracketed section labels can be Verse, Pre-Chorus, Chorus, Bridge, Intro, Outro, Solo or End with an optional number. `[A]` and `[B]` are chords. Unsupported tokens fail the request. If the disabled cache is modified, move it aside to regenerate rather than approving a changed bundle.

After `cargo build --workspace --locked --offline`, run `cargo test --locked --offline -p bridle --test create_tool -- --ignored` and `cargo test --locked --offline -p bridle --bin bridleos reject_faulty -- --ignored`.
