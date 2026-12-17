# bridleos

Entry-point crate for **BridleOS**, an adaptive, plugin-first foundation built on
a small, offline-first Rust microkernel. Early development: expect breaking changes.

This crate currently re-exports the kernel primitives from `bridleos-core`:
hierarchical contexts and fibers, scoped services, an event bus, and
consequence-tiered capability policy.

```rust
use bridleos::DeterministicClassifier;
use bridleos::{EventBus, ServiceRegistry};
```

The daemon, CLI, and TUI are not published yet.
