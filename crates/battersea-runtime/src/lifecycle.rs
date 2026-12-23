//! Accepted execution identity, terminal outcomes and the common activation driver.
use crate::{error_codes, ErrorClass, EventKind, ExecutionHost};
use async_trait::async_trait;
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, panic::AssertUnwindSafe};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunIdentity {
    pub run_id: String,
    pub flow_key: String,
    pub graph_revision: String,
    pub catalogue_revision: String,
    pub configuration_revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Succeeded,
    Failed { code: String, message: String },
    Cancelled { message: String },
    Interrupted { message: String },
}
impl Outcome {
    pub fn from_error(error: &crate::Error) -> Self {
        match error.class() {
            ErrorClass::Cancelled => Self::Cancelled {
                message: error.message().into(),
            },
            ErrorClass::Interrupted => Self::Interrupted {
                message: error.message().into(),
            },
            ErrorClass::InvalidRequest | ErrorClass::Internal => Self::Failed {
                code: error.code().into(),
                message: error.message().into(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum RunPhase {
    Accepted,
    /// Execution drained; the host still owes its durable commit.
    CompletionPending,
    Terminal {
        outcome: Outcome,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub identity: RunIdentity,
    pub phase: RunPhase,
}

/// Storage and product effects at the activation boundary. Acceptance must be
/// durable before returning. A pending completion may be reconciled without
/// running the graph again; it must never authorise provider redispatch.
// async_trait adds must_use to boxed futures; dispatch arguments retain the port contract.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait ActivationHost: ExecutionHost {
    fn durability(
        &self,
        _runtime: &Self::State,
    ) -> Result<Option<crate::durable::Durability>, crate::Error> {
        Ok(None)
    }
    fn restore_host_state(
        &self,
        _scheduler: crate::SchedulerState,
        _state: crate::recovery::VersionedState,
    ) -> Result<Self::State, crate::Error> {
        Err(crate::Error::invalid_request(
            error_codes::UNSUPPORTED_HOST_OPERATION,
            "Host does not implement checkpoint restoration.",
        ))
    }
    /// The host's own checks of a flow before it accepts a run. The driver checks the
    /// execution contract itself.
    fn validate_activation(&self, _runtime: &Self::State) -> Result<(), crate::Error> {
        Ok(())
    }
    /// Records that the run is accepted. A host with durable storage writes the record here.
    async fn accept_activation(
        &self,
        _runtime: &Self::State,
        _node: &str,
    ) -> Result<(), crate::Error> {
        Ok(())
    }
    /// The host's work on an accepted run before the first node runs.
    async fn preflight_activation(&self, _runtime: &mut Self::State) -> Result<(), crate::Error> {
        Ok(())
    }
    /// Commits what the run staged to the application's storage.
    async fn complete_execution(&self, _runtime: &mut Self::State) -> Result<(), crate::Error> {
        Ok(())
    }
    /// Records the phase a run reached.
    async fn retain_execution_phase(
        &self,
        _runtime: &Self::State,
        _phase: RunPhase,
    ) -> Result<(), crate::Error> {
        Ok(())
    }

    async fn run_activation(
        &self,
        runtime: &mut Self::State,
        node: &str,
        values: HashMap<String, Value>,
        token: CancellationToken,
    ) -> Result<(), crate::Error> {
        battersea_flow::execution::validate_execution_contract(&runtime.flow, &runtime.definitions)
            .map_err(|issue| {
                crate::Error::invalid_request(
                    error_codes::INVALID_EXECUTION_CONTRACT,
                    crate::failure::wrapping(
                        "Flow violates the execution contract.",
                        issue.message,
                    ),
                )
            })?;
        self.handlers()
            .validate(runtime.definitions.values())
            .map_err(|message| {
                crate::Error::invalid_request(
                    error_codes::UNKNOWN_HANDLER,
                    crate::failure::wrapping("Flow handler is not registered.", message),
                )
            })?;
        self.validate_activation(runtime)?;
        let value_bytes = crate::pump::measure(
            &values,
            runtime.flow.execution.limits.node_retained_bytes as usize,
        )
        .map_err(crate::pump::PumpError::into_error)?;
        runtime.activation_values_charge = Some(
            runtime
                .retention
                .reserve(0, value_bytes, Some(node))
                .map_err(|message| {
                    crate::Error::invalid_request(
                        error_codes::CAPACITY_EXHAUSTED,
                        crate::failure::wrapping(
                            "Activation values exceed retention capacity.",
                            message,
                        ),
                    )
                })?,
        );
        runtime.activated_node_id = Some(node.into());
        runtime.activation_values = values.clone();
        runtime.activation_token = token.clone();
        self.accept_activation(runtime, node).await?;
        if let Some(durability) = self.durability(runtime)? {
            let identity = crate::durable::identity(runtime, durability.configuration_revision)
                .map_err(crate::durable::recovery_error)?;
            let checkpoint = crate::durable::capture(self, runtime)?;
            let journal = crate::recovery::Journal::accept(durability.store, identity, checkpoint)
                .map_err(crate::durable::recovery_error)?;
            runtime.recovery = Some(crate::durable::DurableExecution::new(journal));
        }
        self.publish_execution_record(
            runtime,
            node,
            EventKind::ActivationAccepted,
            "Activation accepted.".into(),
            None,
        )
        .await;
        self.drive_activation(runtime, node, token).await
    }

    fn restore_activation(
        &self,
        journal: &crate::recovery::Journal,
    ) -> Result<Self::State, crate::Error> {
        use crate::durable::{recovery_error, ExecutionCheckpoint};
        let accepted = ExecutionCheckpoint::from_state(&journal.record().accepted_checkpoint)
            .map_err(recovery_error)?;
        let checkpoint = ExecutionCheckpoint::from_state(&journal.record().checkpoint)
            .map_err(recovery_error)?;
        checkpoint
            .scheduler
            .validate_plan(&accepted.scheduler)
            .map_err(recovery_error)?;
        let accepted_scheduler = accepted.restore(self)?;
        let scheduler = checkpoint.restore(self)?;
        let runtime = self.restore_host_state(scheduler, checkpoint.host)?;
        let durability = self.durability(&runtime)?.ok_or_else(|| {
            crate::Error::invalid_request(
                error_codes::DURABLE_STORAGE_REQUIRED,
                "Resume requires durable storage.",
            )
        })?;
        let expected =
            crate::durable::identity(&accepted_scheduler, durability.configuration_revision)
                .map_err(recovery_error)?;
        journal
            .validate_identity(&expected)
            .map_err(recovery_error)?;
        self.validate_activation(&runtime)?;
        Ok(runtime)
    }

    async fn resume_activation(
        &self,
        runtime: &mut Self::State,
        mut journal: crate::recovery::Journal,
        expected_revision: u64,
        token: CancellationToken,
    ) -> Result<(), crate::Error> {
        // Restore again after acquiring ownership, so caller mutations cannot select new work.
        *runtime = self.restore_activation(&journal)?;
        if runtime.cancellation_requested {
            return Err(crate::Error::cancelled(
                error_codes::ACTIVATION_CANCELLED,
                "Checkpoint records a cancelled activation.",
            ));
        }
        journal
            .claim_resume(expected_revision)
            .map_err(crate::durable::recovery_error)?;
        runtime.event_attempt = journal.record().revision;
        let node = runtime.activated_node_id.clone().ok_or_else(|| {
            crate::Error::invalid_request(
                error_codes::INCOMPATIBLE_CHECKPOINT,
                "Checkpoint has no activation entry.",
            )
        })?;
        runtime.activation_token = token.clone();
        runtime.recovery = Some(crate::durable::DurableExecution::new(journal));
        crate::marking::publish_all(self, runtime, &node, "Restored edge marking.").await;
        self.drive_activation(runtime, &node, token).await
    }

    async fn continue_activation(
        &self,
        runtime: &mut Self::State,
        node: &str,
        token: &CancellationToken,
    ) -> Result<(), crate::Error> {
        use crate::durable::{begin, finish, publish, Continuation};
        loop {
            self.check_cancelled(runtime, token)?;
            match runtime.continuation {
                Continuation::Preflight => {
                    begin::<Self>(runtime, node, "preflight")?;
                    self.preflight_activation(runtime).await?;
                    loop {
                        while self.progress_delivery(runtime, token).await? {}
                        if !self.evaluate_ready_logic_nodes(runtime).await? {
                            break;
                        }
                    }
                    runtime.continuation = Continuation::Activate;
                    finish(self, runtime)?;
                }
                Continuation::Activate => {
                    begin::<Self>(runtime, node, "activate")?;
                    let values = runtime.activation_values.clone();
                    self.execute_flow_node(runtime, node, Some(&values), token)
                        .await?;
                    if runtime.producers.get(node).is_some_and(|producer| {
                        producer.phase == battersea_flow::FlowPortPhase::Snapshot
                    }) {
                        self.await_snapshot_phase(runtime, node, token).await?;
                    }
                    runtime.continuation = Continuation::Sources;
                    finish(self, runtime)?;
                }
                Continuation::Sources => {
                    while self.progress_delivery(runtime, token).await? {}
                    self.materialize_snapshot_sources(runtime, node, token)
                        .await?;
                    runtime.continuation = Continuation::Drain;
                    publish(self, runtime)?;
                }
                Continuation::Drain => {
                    self.drain_flow_work(runtime, token).await?;
                    runtime.continuation = Continuation::Complete;
                    publish(self, runtime)?;
                }
                Continuation::Complete => {
                    begin::<Self>(runtime, node, "complete_execution")?;
                    self.complete_execution(runtime).await?;
                    runtime.continuation = Continuation::Finished;
                    finish(self, runtime)?;
                }
                Continuation::Finished => return Ok(()),
            }
        }
    }

    async fn drive_activation(
        &self,
        runtime: &mut Self::State,
        node: &str,
        token: CancellationToken,
    ) -> Result<(), crate::Error> {
        let work = self.continue_activation(runtime, node, &token);
        let mut result = tokio::select! {
            biased;
            _ = token.cancelled() => Err(crate::Error::cancelled(error_codes::ACTIVATION_CANCELLED, "Flow activation cancelled.")),
            result = AssertUnwindSafe(work).catch_unwind() => result.unwrap_or_else(|_| Err(crate::Error::interrupted(error_codes::ACTIVATION_PANICKED, "Activation task panicked."))),
        };
        if result.is_ok() && runtime.recovery.is_some() {
            match crate::durable::capture(self, runtime) {
                Ok(checkpoint) => {
                    let recovery = runtime.recovery.as_mut().unwrap();
                    if let Err(error) = recovery.journal.execution_complete(checkpoint) {
                        recovery.failed = true;
                        result = Err(crate::durable::recovery_error(error));
                    }
                }
                Err(error) => {
                    runtime.recovery.as_mut().unwrap().failed = true;
                    result = Err(error);
                }
            }
        }
        if result
            .as_ref()
            .is_err_and(|error| error.class() == ErrorClass::Interrupted)
        {
            if let Some(recovery) = runtime.recovery.as_mut() {
                recovery.failed = true;
            }
        }
        if runtime
            .recovery
            .as_ref()
            .is_some_and(|recovery| recovery.failed)
        {
            runtime.producers.clear();
            // A Battersea code that named the cause names the recovery.
            let (reason, message) = match result {
                Ok(()) => (
                    error_codes::EXECUTION_INTERRUPTED,
                    crate::Failure::from("Checkpoint publication failed."),
                ),
                Err(error) => (
                    error_codes::declared(error.reason_code())
                        .unwrap_or(error_codes::EXECUTION_INTERRUPTED),
                    error.failure().clone(),
                ),
            };
            return Err(crate::Error::interrupted(reason, message));
        }
        if let (Some(recovery), Err(error)) = (runtime.recovery.as_mut(), &result) {
            recovery
                .journal
                .abandon("activation-driver", error.message())
                .map_err(crate::durable::recovery_error)?;
        }
        runtime.producers.clear();
        runtime.data_queue.clear();
        runtime.control_queue.clear();
        crate::marking::publish_all(self, runtime, node, "Activation ended.").await;
        runtime.input_tokens.clear();
        runtime.handled_failures.clear();
        runtime.active_delivery_groups.clear();
        runtime.activation_values.clear();
        runtime.activation_values_charge.take();
        let phase = match &result {
            Ok(()) => RunPhase::CompletionPending,
            Err(error) => RunPhase::Terminal {
                outcome: Outcome::from_error(error),
            },
        };
        // A failed phase write leaves the accepted intent pending on disk.
        self.retain_execution_phase(runtime, phase.clone()).await?;
        self.publish_execution_record(
            runtime,
            node,
            EventKind::ActivationExecutionFinished,
            "Activation execution finished.".into(),
            Some(serde_json::to_value(phase).expect("serialisable phase")),
        )
        .await;
        result
    }
}
