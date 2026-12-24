//! Copyright (c) Scott A Dixon
//!
//! What an application supplies once for every kit it mounts: the coordinator of the kits'
//! work, and spend.
use async_trait::async_trait;
use battersea_model::{Reservation, Usage};
use battersea_runtime::{Error, ExecutionHost};
use battersea_work::{Coordinator, Store};
use std::sync::Arc;

/// The refusal codes of [`Host`], which a node of any kit may fail with.
pub mod codes {
    /// The host refused a spend reservation; nothing was dispatched.
    pub const SPEND_REFUSED: &str = "kit.spend_refused";
}

/// An [`ExecutionHost`] that mounts kits. A kit's port extends it, so an application
/// implements it once, whichever kits it mounts. `contracts/kits.md` states each
/// operation's contract.
#[async_trait]
pub trait Host: ExecutionHost {
    /// The store the application keeps the coordinator's entries in.
    type Work: Store + 'static;
    /// The coordinator that holds the passes of every kit the host mounts.
    fn work(&self, state: &Self::State) -> Arc<Coordinator<Self::Work>>;
    /// Sets spend aside for one model call by `node`, which `estimate` states the figures
    /// of. A refusal is [`codes::SPEND_REFUSED`], raised as a recoverable error.
    async fn reserve(
        &self,
        state: &mut Self::State,
        node: &str,
        estimate: Usage,
    ) -> Result<Reservation, Error>;
    /// Settles `reservation` with the usage its call reported. A call that failed states
    /// no usage.
    async fn settle(
        &self,
        state: &mut Self::State,
        reservation: Reservation,
        usage: Usage,
    ) -> Result<(), Error>;
}
