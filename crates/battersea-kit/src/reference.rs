//! Copyright (c) Scott A Dixon
//!
//! An in-memory execution host on a [`ManualClock`]: a kit's own test host and the oracle
//! its conformance suite compares against. It makes no durable commitment and has no
//! checkpoints.
use crate::Host;
use async_trait::async_trait;
use battersea_flow::{
    registry::Registry, FlowActionPortDefinition, FlowNode, FlowNodeDefinition,
    FlowSignalPortDefinition,
};
use battersea_model::{Failure, ManualClock, Reservation, Usage};
use battersea_runtime::{
    error_codes, ActivationHost, Error, ExecutionEvent, ExecutionHost, HandlerRegistry, Run,
    RunPhase, SchedulerState,
};
use battersea_work::{Coordinator, MemoryStore, Pass};
use std::{
    collections::{HashMap, HashSet},
    marker::PhantomData,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// The reference host's own refusal codes, beside the runtime's `error_codes`.
pub mod codes {
    /// A second acceptance of the same run.
    pub const ALREADY_ACCEPTED: &str = "already_accepted";
}

/// Computes a logic node's signal outputs; the generic kit supplies one for its gates.
pub type LogicOutputs = dyn Fn(
        &FlowNode,
        &FlowNodeDefinition,
        &[FlowActionPortDefinition],
        &[FlowSignalPortDefinition],
        &HashSet<String>,
        bool,
    ) -> Result<Vec<String>, String>
    + Send
    + Sync;

/// What a kit's port does to the run state when an activation completes.
pub type Completion<X> = dyn Fn(&mut Run<X>) -> Result<(), String> + Send + Sync;

/// A kit's state on the reference host: a store that every run on the host shares, and the
/// run's own state.
pub struct Shared<S, R> {
    store: Arc<Mutex<S>>,
    pub run: R,
}
impl<S, R> Shared<S, R> {
    /// A run with a store of its own.
    pub fn new(store: S, run: R) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            run,
        }
    }
    /// Another run, sharing this state's store.
    pub fn another_run(&self, run: R) -> Self {
        Self {
            store: self.store.clone(),
            run,
        }
    }
    /// The store, locked.
    pub fn store(&self) -> MutexGuard<'_, S> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The spend a reference host has left to admit and has settled.
#[derive(Default)]
struct Spend {
    ledger: Vec<(Reservation, Usage)>,
    budget: Option<u64>,
    reserved: u64,
}

/// An in-memory [`Host`] whose state carries the kit's `X` and whose clock is a
/// [`ManualClock`]. It records execution events, run phases and settled spend, and holds
/// the coordinator of the kit's passes over a [`MemoryStore`].
pub struct ReferenceHost<X: Send + Sync + 'static> {
    handlers: HandlerRegistry<Self>,
    clock: Arc<ManualClock>,
    registry: Registry,
    logic: Option<Arc<LogicOutputs>>,
    completion: Option<Arc<Completion<X>>>,
    events: Mutex<Vec<ExecutionEvent>>,
    phases: Mutex<HashMap<String, RunPhase>>,
    work: Arc<Coordinator<MemoryStore>>,
    spend: Mutex<Spend>,
    _kit: PhantomData<fn() -> X>,
}

impl<X: Send + Sync + 'static> ReferenceHost<X> {
    pub fn new(handlers: HandlerRegistry<Self>, clock: Arc<ManualClock>) -> Self {
        Self {
            handlers,
            work: Arc::new(coordinator(&clock, vec![])),
            spend: Mutex::default(),
            clock,
            registry: Registry::default(),
            logic: None,
            completion: None,
            events: Mutex::default(),
            phases: Mutex::default(),
            _kit: PhantomData,
        }
    }
    /// Converts automation writes with `registry`, which holds the kit's parameter datatypes.
    /// Without one the host knows the built-in datatypes only.
    pub fn with_registry(mut self, registry: Registry) -> Self {
        self.registry = registry;
        self
    }
    /// Evaluates logic nodes with `logic`; without one the host refuses them.
    pub fn with_logic(
        mut self,
        logic: impl Fn(
                &FlowNode,
                &FlowNodeDefinition,
                &[FlowActionPortDefinition],
                &[FlowSignalPortDefinition],
                &HashSet<String>,
                bool,
            ) -> Result<Vec<String>, String>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.logic = Some(Arc::new(logic));
        self
    }
    /// Runs `completion` on the run state when an activation completes, before the host
    /// retains the completion phase; its error is an internal error of the activation.
    pub fn with_completion(
        mut self,
        completion: impl Fn(&mut Run<X>) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.completion = Some(Arc::new(completion));
        self
    }
    /// Coordinates the kit's `passes`, on the host's clock, in place of no pass.
    pub fn with_passes(mut self, passes: Vec<Pass>) -> Self {
        self.work = Arc::new(coordinator(&self.clock, passes));
        self
    }
    pub fn clock(&self) -> &Arc<ManualClock> {
        &self.clock
    }
    /// The coordinator [`Host::work`] returns for every run.
    pub fn coordinator(&self) -> &Arc<Coordinator<MemoryStore>> {
        &self.work
    }
    /// Lets runs reserve `budget` tokens more; `None` is unbounded, as a new host is.
    pub fn set_budget(&self, budget: Option<u64>) {
        self.spend().budget = budget;
    }
    /// The tokens the host still lets runs reserve.
    pub fn budget(&self) -> Option<u64> {
        self.spend().budget
    }
    /// Settled reservations with the usage that settled each, in order.
    pub fn ledger(&self) -> Vec<(Reservation, Usage)> {
        self.spend().ledger.clone()
    }
    fn spend(&self) -> std::sync::MutexGuard<'_, Spend> {
        self.spend.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// A run state around `scheduler` carrying `kit`.
    pub fn state(&self, scheduler: SchedulerState, kit: X) -> Run<X> {
        Run::new(scheduler, kit)
    }
    /// Every execution event recorded, in order.
    pub fn events(&self) -> Vec<ExecutionEvent> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    /// The execution events recorded for `run_id`, in order.
    pub fn run_events(&self, run_id: &str) -> Vec<ExecutionEvent> {
        self.events()
            .into_iter()
            .filter(|event| event.run_id == run_id)
            .collect()
    }
    /// The last phase retained for `run_id`.
    pub fn phase(&self, run_id: &str) -> Option<RunPhase> {
        self.phases
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run_id)
            .cloned()
    }
}

fn coordinator(clock: &Arc<ManualClock>, passes: Vec<Pass>) -> Coordinator<MemoryStore> {
    Coordinator::new(MemoryStore::default(), clock.clone(), passes).expect("the kit's passes")
}

#[async_trait]
impl<X: Send + Sync + 'static> Host for ReferenceHost<X> {
    type Work = MemoryStore;
    fn work(&self, _state: &Self::State) -> Arc<Coordinator<MemoryStore>> {
        self.work.clone()
    }
    /// Refuses an estimate whose input and output tokens exceed the budget, and takes the
    /// tokens of one it admits from the budget.
    async fn reserve(
        &self,
        _state: &mut Self::State,
        node: &str,
        estimate: Usage,
    ) -> Result<Reservation, Error> {
        let tokens = estimate.input_tokens.unwrap_or(0) + estimate.output_tokens.unwrap_or(0);
        let mut spend = self.spend();
        if let Some(budget) = spend.budget {
            if tokens > budget {
                return Err(Error::recoverable(
                    crate::codes::SPEND_REFUSED,
                    Failure::from("Tokens exceed the budget the host allows.")
                        .with_context("tokens", tokens)
                        .with_context("budget", budget),
                ));
            }
            spend.budget = Some(budget - tokens);
        }
        spend.reserved += 1;
        Ok(Reservation {
            id: format!("reservation-{}", spend.reserved),
            node: node.into(),
            estimate,
        })
    }
    async fn settle(
        &self,
        _state: &mut Self::State,
        reservation: Reservation,
        usage: Usage,
    ) -> Result<(), Error> {
        self.spend().ledger.push((reservation, usage));
        Ok(())
    }
}

#[async_trait]
impl<X: Send + Sync + 'static> ExecutionHost for ReferenceHost<X> {
    type State = Run<X>;
    fn handlers(&self) -> &HandlerRegistry<Self> {
        &self.handlers
    }
    fn registry(&self) -> &Registry {
        &self.registry
    }
    async fn execution_event(&self, _runtime: &Self::State, event: ExecutionEvent) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
    }
    fn prepare_logic_outputs(
        &self,
        node: &FlowNode,
        definition: &FlowNodeDefinition,
        actions: &[FlowActionPortDefinition],
        signals: &[FlowSignalPortDefinition],
        fired: &HashSet<String>,
        enabled: bool,
    ) -> Result<Vec<String>, Error> {
        let Some(logic) = &self.logic else {
            return Err(Error::invalid_request(
                error_codes::UNSUPPORTED_HOST_OPERATION,
                "The reference host was built without a logic evaluator.",
            ));
        };
        logic(node, definition, actions, signals, fired, enabled).map_err(|message| {
            Error::invalid_request(
                error_codes::UNSUPPORTED_HANDLER_OPERATION,
                battersea_runtime::Failure::from("Logic evaluation failed.")
                    .caused_by_text(message),
            )
        })
    }
}

#[async_trait]
impl<X: Send + Sync + 'static> ActivationHost for ReferenceHost<X> {
    async fn accept_activation(&self, runtime: &Self::State, _node: &str) -> Result<(), Error> {
        let mut phases = self.phases.lock().unwrap_or_else(PoisonError::into_inner);
        if phases.contains_key(&runtime.run_id) {
            return Err(Error::invalid_request(
                codes::ALREADY_ACCEPTED,
                battersea_runtime::Failure::from("Run was already accepted.")
                    .with_context("run", runtime.run_id.as_str()),
            ));
        }
        phases.insert(runtime.run_id.clone(), RunPhase::Accepted);
        Ok(())
    }
    async fn complete_execution(&self, runtime: &mut Self::State) -> Result<(), Error> {
        match &self.completion {
            Some(completion) => completion(runtime).map_err(|message| {
                Error::internal(
                    battersea_runtime::Failure::from("Execution completion failed.")
                        .caused_by_text(message),
                )
            }),
            None => Ok(()),
        }
    }
    async fn retain_execution_phase(
        &self,
        runtime: &Self::State,
        phase: RunPhase,
    ) -> Result<(), Error> {
        self.phases
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(runtime.run_id.clone(), phase);
        Ok(())
    }
}
