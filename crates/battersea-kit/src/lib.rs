//! Copyright (c) Scott A Dixon
//!
//! What every kit needs: the [`Kit`] descriptor with its name checks, the in-memory
//! [`ReferenceHost`] on a manual clock, [`Host`], which every kit's port extends, what a kit's
//! nodes share ([`node`], [`schema`] and [`Versioned`]) and, behind the `conformance` feature, the
//! differential harness an application runs against its own host. `contracts/kits.md`
//! defines the parts of a kit and the rules this crate enforces.
pub use battersea_model::clock;
pub use battersea_model::{Clock, ManualClock};
pub mod host;
pub mod kit;
pub use host::{codes, Host};
pub use kit::{pascal_case, Kit, KitError, GENERIC_KIT, SHARED_TOKEN_TYPES};
pub mod node;
pub mod reference;
pub mod schema;
mod state;
pub use reference::ReferenceHost;
pub use schema::Options;
pub use state::Versioned;
#[cfg(feature = "conformance")]
pub mod conformance;
pub mod text;
