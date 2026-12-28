//! Cache-first memory engine for local coding agents.
//!
//! Four of the five planned tiers live here:
//!
//! * [`prefix`]: Tier 0, a byte-stable prompt prefix that keeps the KV cache warm.
//! * [`context`]: Tier 1, an append-only working context with batched, reversible folding.
//! * [`store`] and [`recall`]: Tier 2, atoms in one SQLite file with hybrid retrieval.
//! * [`code`]: Tier 2, an index of definitions and the calls between them.
//! * [`store`]: Tier 3, an append-only ledger of every turn.
//!
//! Tier 4 (offline consolidation) is not implemented yet.

pub mod code;
pub mod context;
pub mod embed;
mod error;
pub mod geometry;
pub mod prefix;
pub mod recall;
pub mod scrub;
pub mod store;

pub use error::{MemoryError, Result};

/// Cheap token estimate used for budgeting. Real counts come from the server's
/// `usage` field; this only has to be stable and roughly right for code.
pub fn estimate_tokens(text: &str) -> usize {
    (text.len() * 2).div_ceil(7)
}
