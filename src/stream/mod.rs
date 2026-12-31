//! NDJSON stream parser for Claude Code's `--output-format stream-json`.
//!
//! Two-layer design:
//!   Layer 1 — `StreamLine` / `StreamEvent`: 1:1 with the wire format (stable, serde).
//!   Layer 2 — `RichEvent`: Allele's internal representation (can evolve independently).
//!
//! The `StreamParser` transforms Layer 1 → Layer 2, accumulating partial JSON
//! for tool inputs and extracting semantic events like `EditDiff`.

mod parser;
mod prompt;
mod tool_output;
pub(crate) mod types;
// The ledger and adapter model are foundational APIs consumed incrementally by
// later work (narrative projection, transcript reader). Allow dead_code so each
// stacked change builds clean before its consumer lands.
#[allow(dead_code)]
mod adapter;
#[allow(dead_code)]
mod ledger;

pub use types::*;
// Parser types (StreamParser/ParsedLine/Coverage) are now reached through the
// adapter layer (DEV-32); keep them re-exported as public API but don't warn
// when nothing names them via `crate::stream::` directly.
pub use adapter::*;
pub use ledger::*;
#[allow(unused_imports)]
pub use parser::*;
pub(crate) use prompt::{
    added_on_paired_mac, on_paired_mac, CARRY_ON, DISPATCH_LINE, NO_REPLY_LINE,
};
pub use prompt::{unwrapped, Prompt, Sender};
pub use tool_output::{Picture, ToolOutput, ToolPicture};
