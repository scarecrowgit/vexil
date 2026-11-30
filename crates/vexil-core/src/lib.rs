//! Vexil core: domain types, value validation, segment rules, the evaluation engine and the
//! Flagsmith wire format. No IO; compiles to `wasm32-unknown-unknown` so the admin UI can run the
//! exact same evaluation code as the runtime.
//!
//! See `docs/design/03-evaluation.md` (semantics) and `docs/dev/crates.md` (API contract).

pub mod document;
pub mod eval;
pub mod names;
pub mod rules_api;
pub mod segment;
pub mod traits;
pub mod value;
pub mod wire;

pub use document::{EnvironmentData, EnvironmentDocument, Snapshot};
pub use eval::{EvaluatedFlag, Reason, evaluate};
pub use segment::{CompiledSegment, Condition, Operator, RuleNode, RuleType};
pub use traits::{Trait, TraitValue};
pub use value::ValueKind;
