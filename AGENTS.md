# Agent Guidelines for BridleOS

## Documentation Maintenance
- **Keep `README.md` current and general:** It is a high-level brochure. Update it when published packages, setup steps, or CLI usage change. Do not add roadmaps, status checklists, or to-do lists.
- **Docs describe the current state:** Anything added under `docs/` must describe how the project works today. Plans and design notes live outside this repository.

## Architectural Principles
- **Offline-first, cloud as an upgrade:** Core functionality must run locally without internet access; cloud models and classifiers (e.g., TypeSafe Jev, frontier LLMs) sit behind kernel traits as optional upgrades.
- **Strict decoupling:** Keep `crates/bridle-core` minimal and independent of the daemon, CLI, or storage implementations.
- **Consequence-tiered capabilities:** Enforce static capability checks (`Tier0Auto`, `Tier1Sandboxed`, `Tier2ApprovalRequired`) in the kernel—never bypass user approval for Tier 2 capabilities.
- **Verify changes:** Run `cargo test` before completing any code changes and keep the workspace free of compiler warnings.
