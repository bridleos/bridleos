//! `bridle-store`: Local-first `libSQL` persistence for Bridle.
//!
//! Splits persistence cleanly into:
//! - [`GlobalStore`] (`~/.local/share/bridle/global.db`) for known projects and user preferences
//! - [`ProjectStore`] (`<project>/.bridle/state.db`) for capability grants, plugin snapshots,
//!   plugin-scoped KV state, audit logs, and historical turns.

pub mod error;
pub mod global;
pub mod learning;
pub mod memory;
pub mod project;
pub mod traces;

pub use error::{Result, StoreError};
pub use global::{GlobalStore, ProjectRecord};
pub use memory::{EMBEDDING_DIM, MemoryHit, TurnRecord};
pub use project::{AgentRunEvent, AgentRunRecord, PluginSnapshot, ProjectStore};
pub use traces::{AdapterRecord, CommandHabit, ToolTrace};
