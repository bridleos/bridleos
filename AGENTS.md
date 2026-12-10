# Agent Guidelines for Bridle

## Documentation Maintenance
- **Keep `README.md` up to date:** Whenever you add a new crate, implement a new feature, complete a roadmap milestone, or change architecture/CLI usage, update `README.md` (status checklist, quickstart, and doc links) in the same change so it stays an accurate, high-level brochure for the project.

## Architectural Principles
- **Offline-first, cloud as an upgrade:** Core functionality must run locally without internet access; cloud models and classifiers (e.g., TypeSafe Jev, frontier LLMs) sit behind kernel traits as optional upgrades.
- **Strict decoupling:** Keep `crates/bridle-core` minimal and independent of the daemon, CLI, or storage implementations.
- **Consequence-tiered capabilities:** Enforce static capability checks (`Tier0Auto`, `Tier1Sandboxed`, `Tier2ApprovalRequired`) in the kernel—never bypass user approval for Tier 2 capabilities.
- **Verify changes:** Run `cargo test` before completing any code changes and keep the workspace free of compiler warnings.
