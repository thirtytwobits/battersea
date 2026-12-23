//! Copyright (c) Scott A Dixon
//!
//! The differential conformance harness of `contracts/kits.md`. A kit plays each case on
//! its reference host and on the application's host, both on a [`ManualClock`] the suite
//! owns, and reports the first divergence in outcome, execution events or the port's
//! observable state.
use crate::{Kit, Options, ReferenceHost};
use battersea_flow::{
    catalog::Catalog, dsl::parse_flow_dsl, registry::Registry, FlowExecutionLimits, FlowQueueLimits,
};
use battersea_model::{Failure, ManualClock, Reservation};
use battersea_runtime::{
    ActivationHost, Error, ExecutionEvent, ExecutionHost, HandlerRegistry, RegistryBuilder, Run,
    SchedulerState,
};
use battersea_work::{Coordinator, EntryKey, PassName, Store};
use futures_util::future::{select, Either};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    pin::pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// The clock reading every case starts from, in milliseconds since the Unix epoch.
pub const EPOCH_MS: u64 = 1_700_000_000_000;

/// One case: a flow in text source, the activation, the clock steps taken during the run
/// and the port operations performed before it.
#[derive(Debug, Clone)]
pub struct Case<Op = ()> {
    /// Names the case in a report and is the run id on both hosts.
    pub name: String,
    pub flow: String,
    /// The activated node.
    pub node: String,
    pub values: HashMap<String, Value>,
    /// Each step advances the clock once the activation waits on a timer. A wait after the
    /// last step fails the case unless `cancel` is set.
    pub steps: Vec<Duration>,
    /// Cancels the activation at the wait after the last step.
    pub cancel: bool,
    pub before: Vec<Op>,
}
impl<Op> Case<Op> {
    /// A case named `name` that activates `node` of `flow` with `values`, with no clock
    /// steps and no operations before it.
    pub fn new(name: &str, flow: String, node: &str, values: Value) -> Self {
        Self {
            name: name.into(),
            flow,
            node: node.into(),
            values: serde_json::from_value(values).expect("activation values"),
            steps: vec![],
            cancel: false,
            before: vec![],
        }
    }
}

/// A flow in text source: `sources` in materialisation order and `body` its nodes and edges.
/// `{queue}` in `body` is the queue a streaming edge declares.
pub fn flow(key: &str, sources: &[&str], body: &str) -> String {
    let limits = serde_json::to_string(&FlowExecutionLimits::default()).expect("limits");
    let sources = serde_json::to_string(sources).expect("sources");
    let queue = serde_json::to_string(&FlowQueueLimits::default()).expect("queue");
    let body = body.replace("{queue}", &queue);
    format!(
        r#"flow 1 "{key}" {{
    version = 3;
    title = "{key}";
    output_encoding = "xml";
    plain_fragment_delimiter = "blank_line";
    whitespace_mode = "trim";
    execution = {{"source_order": {sources}, "limits": {limits}}};
{body}
}}"#
    )
}

/// What the suite composes on every host: the kit, the manifests of its catalogue, its
/// token types and its cases.
pub struct Suite<Op = ()> {
    pub kit: &'static Kit,
    /// The manifests of the catalogue, the kit's first.
    pub manifests: Vec<(&'static str, &'static str)>,
    /// Registers the kit's token types, and its parameter datatypes, on the catalogue's
    /// registry.
    pub register_token_types: fn(&mut Registry, &Options) -> Result<(), String>,
    /// The run's events as the suite compares them: a kit whose records carry what each host
    /// names differently, such as record ids and extensions, replaces those here. A kit
    /// without such records passes [`same_events`].
    pub comparable_events: fn(&[Value]) -> Vec<Value>,
    pub cases: Vec<Case<Op>>,
}
impl<Op> Suite<Op> {
    /// The suite of `kit` over the kit's own manifest.
    pub fn new(
        kit: &'static Kit,
        register_token_types: fn(&mut Registry, &Options) -> Result<(), String>,
        comparable_events: fn(&[Value]) -> Vec<Value>,
        cases: Vec<Case<Op>>,
    ) -> Self {
        Self {
            kit,
            manifests: vec![(kit.name, kit.manifest)],
            register_token_types,
            comparable_events,
            cases,
        }
    }
    /// Registers what the suite's catalogue needs on `registry`: the kit's token types with
    /// the extension schema `true` and, for a kit other than the generic kit, the shared
    /// vocabulary the kit references, as the generic kit registers it.
    pub fn register(&self, registry: &mut Registry) -> Result<(), String> {
        if !self.kit.is_generic() {
            for name in crate::SHARED_TOKEN_TYPES {
                registry
                    .register_token_type(name, json!(true))
                    .map_err(|error| error.to_string())?;
            }
        }
        (self.register_token_types)(
            registry,
            &Options {
                extension_schema: json!(true),
            },
        )
    }
}

/// Events compared as they are.
pub fn same_events(events: &[Value]) -> Vec<Value> {
    events.to_vec()
}

/// How the suite reaches a host.
pub trait Fixture {
    type Host: ActivationHost;
    /// A host with no state, running on `clock`.
    fn host(&self, clock: Arc<ManualClock>) -> Self::Host;
    /// The host's run state around `scheduler`, with no kit state.
    fn state(
        &self,
        host: &Self::Host,
        scheduler: SchedulerState,
    ) -> <Self::Host as ExecutionHost>::State;
    /// The execution events the host recorded for `run_id`.
    fn events(&self, host: &Self::Host, run_id: &str) -> Vec<ExecutionEvent>;
}

/// A kit's reference host as its suite's oracle: `host` builds it around the handlers that
/// `handlers` installs, and `state` is the kit's state in a new run on it.
pub struct Reference<X: Send + Sync + 'static> {
    pub handlers: fn(&mut RegistryBuilder<ReferenceHost<X>>) -> Result<(), String>,
    pub host: fn(HandlerRegistry<ReferenceHost<X>>, Arc<ManualClock>) -> ReferenceHost<X>,
    pub state: fn(&ReferenceHost<X>) -> X,
}
impl<X: Send + Sync + 'static> Fixture for Reference<X> {
    type Host = ReferenceHost<X>;
    fn host(&self, clock: Arc<ManualClock>) -> Self::Host {
        let mut builder = RegistryBuilder::default();
        (self.handlers)(&mut builder).expect("the kit's handlers");
        (self.host)(builder.build(), clock)
    }
    fn state(&self, host: &Self::Host, scheduler: SchedulerState) -> Run<X> {
        host.state(scheduler, (self.state)(host))
    }
    fn events(&self, host: &Self::Host, run_id: &str) -> Vec<ExecutionEvent> {
        host.run_events(run_id)
    }
}

/// Identifiers each host assigns in its own way, each replaced by its kind and its order of
/// appearance, so that two hosts' records compare.
#[derive(Default)]
pub struct Aliases(BTreeMap<String, String>);
impl Aliases {
    /// Numbers `id` if it is new.
    pub fn number(&mut self, kind: &str, id: &str) {
        let next = self.0.len();
        self.0
            .entry(id.to_string())
            .or_insert_with(|| format!("{kind}#{next}"));
    }
    /// The alias of `id`, or `id` itself where it was never numbered.
    pub fn alias(&self, id: &str) -> String {
        self.0.get(id).cloned().unwrap_or_else(|| id.to_string())
    }
    /// Numbers `id` if it is new and returns its alias.
    pub fn next(&mut self, kind: &str, id: &str) -> String {
        self.number(kind, id);
        self.alias(id)
    }
    /// `reservation` as a suite compares it, its id numbered and replaced by its alias.
    pub fn reservation(&mut self, reservation: &Reservation) -> Value {
        json!({
            "id": self.next("reservation", &reservation.id),
            "node": reservation.node,
            "estimate": reservation.estimate,
        })
    }
    /// Each of `held` as [`reservation`](Self::reservation) gives it.
    pub fn reservations(&mut self, held: &[Reservation]) -> Vec<Value> {
        held.iter().map(|held| self.reservation(held)).collect()
    }
}

/// `events` with `change` applied to the value of each token an event carries, named by its
/// token type.
pub fn with_tokens(events: &[Value], mut change: impl FnMut(&str, &mut Value)) -> Vec<Value> {
    events
        .iter()
        .map(|event| {
            let mut event = event.clone();
            let token_type = event["detail"]["tokenType"].as_str().map(str::to_owned);
            if let (Some(token_type), Some(value)) =
                (token_type, event.pointer_mut("/detail/value"))
            {
                change(&token_type, value);
            }
            event
        })
        .collect()
}

/// Makes the entry under each of `keys` due on `work` and leases them all to the
/// coordinator's next assignment.
pub async fn lease<S: Store>(work: &Coordinator<S>, keys: &[EntryKey]) -> Result<(), String> {
    for key in keys {
        work.make_due(key.clone(), None)
            .await
            .map_err(|error| error.to_string())?;
    }
    match work.next().await.map_err(|error| error.to_string())? {
        Some(assignment) if assignment.entries == keys => Ok(()),
        other => Err(format!("the coordinator leased {other:?}")),
    }
}

/// The message of a port's `error`, as a case's failure reports it.
pub fn message(error: Error) -> String {
    error.message().to_string()
}

/// `snapshot`, a port's comparable state, with what `work` holds for the kit's `passes`: the
/// passes' `entries`, and under `assignments` what is staged against each of their open
/// assignments.
pub async fn observed<S: Store>(
    snapshot: Result<Value, Error>,
    work: &Coordinator<S>,
    passes: &[&str],
) -> Result<Value, String> {
    let mut observed = snapshot.map_err(message)?;
    let store = work.store();
    let text = |failure: Failure| failure.to_string();
    let mut entries = vec![];
    for pass in passes {
        entries.extend(store.entries(&PassName::from(*pass)).await.map_err(text)?);
    }
    let mut assignments = vec![];
    for assignment in store.assignments().await.map_err(text)? {
        if passes.contains(&assignment.pass.as_str()) {
            let staged = store.staged(&assignment.id).await.map_err(text)?;
            assignments.push(json!({
                "id": assignment.id,
                "entries": assignment.entries,
                "staged": staged,
            }));
        }
    }
    observed["entries"] = json!(entries);
    observed["assignments"] = json!(assignments);
    Ok(observed)
}

/// How a kit reaches its port on a host `H`: applies a case's operations before the
/// activation and observes the port's state after it. A kit implements it once for every
/// `H: Port`; a kit without a port uses [`NoPort`].
pub trait PortAccess<H: ExecutionHost, Op> {
    fn prepare(
        &self,
        host: &H,
        state: &mut H::State,
        operation: &Op,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// The port's observable state, compared between hosts as JSON.
    fn observe(
        &self,
        host: &H,
        state: &H::State,
    ) -> impl Future<Output = Result<Value, String>> + Send;
}

/// The access of a kit without a port: no operations and no observable state.
pub struct NoPort;
impl<H: ExecutionHost> PortAccess<H, ()> for NoPort {
    async fn prepare(
        &self,
        _host: &H,
        _state: &mut H::State,
        _operation: &(),
    ) -> Result<(), String> {
        Ok(())
    }
    async fn observe(&self, _host: &H, _state: &H::State) -> Result<Value, String> {
        Ok(Value::Null)
    }
}

/// How an activation ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Failed {
        code: String,
        reason: Option<String>,
        message: String,
    },
    /// The activation waits on a timer the case does not step; `remaining` is the time to it.
    Waiting {
        remaining: Duration,
    },
}
impl Outcome {
    fn from_result(result: Result<(), Error>) -> Self {
        match result {
            Ok(()) => Self::Completed,
            Err(error) => Self::Failed {
                code: error.code().into(),
                reason: error.reason_code().map(Into::into),
                message: error.message().into(),
            },
        }
    }
    /// Equal outcomes; a failure's message is the host's own wording and is not compared.
    pub fn agrees_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Completed, Self::Completed) => true,
            (
                Self::Failed { code, reason, .. },
                Self::Failed {
                    code: other_code,
                    reason: other_reason,
                    ..
                },
            ) => code == other_code && reason == other_reason,
            _ => false,
        }
    }
}

/// One case played on one host.
#[derive(Debug, Clone)]
pub struct Played {
    pub outcome: Outcome,
    /// The host's execution events for the run, as JSON.
    pub events: Vec<Value>,
    /// The port's observable state after the run.
    pub state: Value,
    /// Clock steps the activation never waited for.
    pub unused_steps: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Reference,
    Candidate,
}
impl std::fmt::Display for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Reference => "reference host",
            Self::Candidate => "candidate host",
        })
    }
}

#[derive(Debug, Clone)]
pub enum Divergence {
    /// The case could not be set up on `side`.
    Setup { side: Side, message: String },
    /// `side` finished with clock steps left: the case expects a wait the host never made.
    UnusedClockSteps { side: Side, remaining: usize },
    /// `side` waits on a timer after the last clock step.
    WaitBeyondSteps { side: Side, remaining: Duration },
    Outcome {
        reference: Outcome,
        candidate: Outcome,
    },
    /// The first event that differs, or the end of one host's events.
    Event {
        index: usize,
        reference: Option<Value>,
        candidate: Option<Value>,
    },
    /// The port's observable state differs.
    State { reference: Value, candidate: Value },
}

/// The first divergence, naming its case.
#[derive(Debug, Clone)]
pub struct CaseFailure {
    pub case: String,
    pub divergence: Box<Divergence>,
}
impl std::fmt::Display for CaseFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "case {:?}: ", self.case)?;
        match &*self.divergence {
            Divergence::Setup { side, message } => write!(f, "{side} setup failed: {message}"),
            Divergence::UnusedClockSteps { side, remaining } => {
                write!(f, "{side} left {remaining} clock step(s) unused")
            }
            Divergence::WaitBeyondSteps { side, remaining } => write!(
                f,
                "{side} waits {remaining:?} on a timer after the last clock step"
            ),
            Divergence::Outcome {
                reference,
                candidate,
            } => write!(f, "outcome {candidate:?} differs from {reference:?}"),
            Divergence::Event {
                index,
                reference,
                candidate,
            } => write!(
                f,
                "event {index} {} differs from {}",
                candidate
                    .as_ref()
                    .map_or("missing".to_string(), Value::to_string),
                reference
                    .as_ref()
                    .map_or("missing".to_string(), Value::to_string)
            ),
            Divergence::State {
                reference,
                candidate,
            } => write!(f, "port state {candidate} differs from {reference}"),
        }
    }
}
impl std::error::Error for CaseFailure {}

/// An event with the host's own error wording removed: the summary and error message of a
/// failure record and the message of a terminal outcome. Codes and every other field stay.
pub fn comparable(event: &Value) -> Value {
    let mut event = event.clone();
    match event["kind"].as_str() {
        Some("node_error" | "node_failure_handled") => {
            event["summary"] = json!("");
            for wording in ["/detail/error/message", "/detail/error/failure/message"] {
                if let Some(message) = event.pointer_mut(wording) {
                    *message = json!("");
                }
            }
        }
        Some("activation_execution_finished") => {
            if let Some(message) = event.pointer_mut("/detail/outcome/message") {
                *message = json!("");
            }
        }
        _ => {}
    }
    event
}

/// Plays `case` on the fixture's host, reaching the kit's port through `access`.
pub async fn play<Op, F: Fixture, A: PortAccess<F::Host, Op>>(
    suite: &Suite<Op>,
    fixture: &F,
    case: &Case<Op>,
    access: &A,
) -> Result<Played, String> {
    let clock = Arc::new(ManualClock::new(EPOCH_MS));
    let host = fixture.host(clock.clone());
    let mut registry = Registry::default();
    suite.register(&mut registry)?;
    for id in host.handlers().ids() {
        registry
            .register_handler(id)
            .map_err(|error| error.to_string())?;
    }
    let catalog =
        Catalog::from_manifests(&suite.manifests, registry).map_err(|error| error.to_string())?;
    let catalog = host.handlers().bind_catalog(catalog)?;
    let flow = parse_flow_dsl(&case.flow).map_err(|error| error.to_string())?;
    let validation = catalog.validate(&flow);
    if !validation.valid {
        return Err(format!("flow is invalid: {:?}", validation.issues));
    }
    let scheduler = SchedulerState::new(case.name.clone(), &flow, catalog.definitions().clone())
        .map_err(|issues| format!("scheduler refused the flow: {issues:?}"))?;
    let mut state = fixture.state(&host, scheduler);
    for operation in &case.before {
        access.prepare(&host, &mut state, operation).await?;
    }
    let taken = AtomicUsize::new(0);
    let token = CancellationToken::new();
    // Advances the clock at each wait the case steps, lets the activation complete the timers
    // the advance reached, then reports the next wait, or cancels the activation there.
    let stepper = async {
        for step in &case.steps {
            clock.timer_within(Duration::MAX).await;
            clock.advance(*step);
            taken.fetch_add(1, Ordering::SeqCst);
            clock.settled().await;
        }
        let remaining = clock.timer_within(Duration::MAX).await;
        if case.cancel {
            token.cancel();
            std::future::pending::<Duration>().await
        } else {
            remaining
        }
    };
    let outcome = {
        let activation =
            pin!(host.run_activation(&mut state, &case.node, case.values.clone(), token.clone(),));
        match select(activation, pin!(stepper)).await {
            Either::Left((result, _)) => Outcome::from_result(result),
            // Dropping the activation here abandons the wait.
            Either::Right((remaining, _activation)) => Outcome::Waiting { remaining },
        }
    };
    let events = fixture
        .events(&host, &case.name)
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    let state = access.observe(&host, &state).await?;
    Ok(Played {
        outcome,
        events,
        state,
        unused_steps: case.steps.len() - taken.load(Ordering::SeqCst),
    })
}

/// Plays every case on both hosts and reports the first divergence.
pub async fn run<Op, R, C, A>(
    suite: &Suite<Op>,
    reference: &R,
    candidate: &C,
    access: &A,
) -> Result<(), CaseFailure>
where
    R: Fixture,
    C: Fixture,
    A: PortAccess<R::Host, Op> + PortAccess<C::Host, Op>,
{
    for case in &suite.cases {
        let failure = |divergence| CaseFailure {
            case: case.name.clone(),
            divergence: Box::new(divergence),
        };
        let expected = play(suite, reference, case, access)
            .await
            .map_err(|message| {
                failure(Divergence::Setup {
                    side: Side::Reference,
                    message,
                })
            })?;
        let actual = play(suite, candidate, case, access)
            .await
            .map_err(|message| {
                failure(Divergence::Setup {
                    side: Side::Candidate,
                    message,
                })
            })?;
        for (side, played) in [(Side::Reference, &expected), (Side::Candidate, &actual)] {
            if let Outcome::Waiting { remaining } = played.outcome {
                return Err(failure(Divergence::WaitBeyondSteps { side, remaining }));
            }
            if played.unused_steps > 0 {
                return Err(failure(Divergence::UnusedClockSteps {
                    side,
                    remaining: played.unused_steps,
                }));
            }
        }
        if !expected.outcome.agrees_with(&actual.outcome) {
            return Err(failure(Divergence::Outcome {
                reference: expected.outcome,
                candidate: actual.outcome,
            }));
        }
        let expected_events = (suite.comparable_events)(&expected.events);
        let actual_events = (suite.comparable_events)(&actual.events);
        let length = expected_events.len().max(actual_events.len());
        for index in 0..length {
            let reference = expected_events.get(index);
            let candidate = actual_events.get(index);
            if reference.map(comparable) != candidate.map(comparable) {
                return Err(failure(Divergence::Event {
                    index,
                    reference: reference.cloned(),
                    candidate: candidate.cloned(),
                }));
            }
        }
        if expected.state != actual.state {
            return Err(failure(Divergence::State {
                reference: expected.state,
                candidate: actual.state,
            }));
        }
    }
    Ok(())
}
