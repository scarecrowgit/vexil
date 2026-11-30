//! Vexil runtime: the public, read-only, Flagsmith-compatible API (`/api/v1/flags/`,
//! `/api/v1/identities/`, …) served from an in-memory snapshot of every environment.
//!
//! * [`start_sync`] loads the snapshot and keeps it current (LISTEN/NOTIFY + revision poll).
//! * [`router`] is the axum router; it never touches the database.
//!
//! See docs/design/04-runtime-api.md, 01-architecture.md and docs/dev/crates.md.

pub mod config;
mod envdoc;
mod http;
pub mod state;
mod sync;

pub use config::{Cidr, Limits, RateSpec, RuntimeConfig, parse_cidrs};
pub use http::router;
pub use state::{RtSnapshot, SnapshotHandle};
pub use sync::{restore_from_disk, start_sync};
