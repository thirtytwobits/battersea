//! Session-independent node execution and host contracts.
mod delivery;
mod error;
pub use error::{Error, ErrorClass};
mod failure;
pub use battersea_flow::FlowFailurePolicy;
pub use battersea_flow::{Failure, FailureDisclosure};
pub use delivery::ProviderEvent;
pub use failure::{HandledNodeFailure, RecoverableNodeFailure};
pub mod checkpoint;
pub mod durable;
pub mod error_codes;
pub mod recovery;
pub mod retention;
pub use retention::{Retained, RetentionBudget};
mod event;
mod handler;
mod lifecycle;
mod marking;
pub use event::{EventKind, ExecutionEvent};
pub use lifecycle::{ActivationHost, Outcome, RunIdentity, RunPhase, RunRecord};
pub mod dispatch;
mod host;
pub mod payload_pump;
pub mod pump;
mod registry;
mod state;
pub use handler::NodeHandler;
pub use host::{order_source_phase_materialization, ExecutionHost};
pub use registry::{ExecutableCatalog, HandlerRegistry, RegistryBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use state::{Run, SchedulerState};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Token {
    pub token_type: String,
    pub value: Value,
}
