# Call report

Status: implemented; designed in [#150](https://github.com/thirtytwobits/battersea/issues/150).

Every model call returns one `CallReport` beside its payload, whatever the payload is: the
call's origin, its exchange with the provider, its usage and its timing.

## Parts

| Part | Form |
|---|---|
| Record | `battersea_model::CallReport`, with `Origin`, `Exchange`, `Usage` and `Timing` |
| Chat | `EngineTextStreamEvent::Report`, one for each provider request |
| Media | `MediaRenderResult::report` |
| Embedding | `Embedded::report` |
| Origin | `ProviderRegistry`, on the reports and failures of each adapter it builds |
| Count | `count_tokens` on `EngineAdapter` and on `EmbeddingAdapter` |
| Timing | `battersea_model::TimingRecorder` |
| Cost | `battersea_telemetry::accounting::PriceCatalogue::cost` and `total` |
| Spend | `battersea_model::Reservation`; `reserve` and `settle` on each kit's port; `battersea_telemetry::accounting::Price::ceiling` |

## Record

```rust
pub struct CallReport {
    pub origin: Origin,
    pub exchange: Exchange,
    pub usage: Usage,
    pub timing: Timing,
}

pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub reasoning_output_tokens: Option<u64>,
    pub cost: Option<Money>,
}

pub struct Timing {
    pub started_at: String,
    pub finished_at: String,
    pub elapsed_ms: u64,
    pub model_processing_ms: Option<u64>,
    pub phases: Vec<TimingPhase>,
}
```

`origin` and `exchange` are the records a [failure](failures.md) carries. A report's exchange
has the dispatch state `accepted` and at least one attempt, with the HTTP status and the
identifiers the provider issued where the adapter knows them. A failure of a call carries the
origin a report of that call carries and the identifiers of the same exchange.

An adapter supplies a report's exchange, usage and timing. The `ProviderRegistry` that builds
the adapter names the origin on each report and each failure, whichever kind of call made it:
the operation, the provider and the backend the host configured, and the model. A report of an
adapter that no registry built states no origin.

`usage` states what the provider reported. A figure the provider does not report is absent.
`input_tokens` includes cache reads and writes, and `output_tokens` includes billed reasoning
tokens. `cost` is the provider's own charge. `Usage::sum` is the usage of several calls
together: each figure is the sum over the calls that report it and is absent when none does,
and charges in more than one currency have no sum.

`timing` is measured on the adapter's `Clock`. `started_at` and `finished_at` are RFC 3339
wall times and `elapsed_ms` is the monotonic time between them. An adapter may record named
phases. `model_processing_ms` is the sum of the phases the adapter marks as model processing,
the whole call where the adapter records no phase, and absent where it records phases and
marks none.

## Chat

A chat stream carries one `Report` event for each provider request. A call with tool rounds
makes one request for each round and one for its answer. The report follows the request's
last output and precedes the tool calls it asked for, the next request's `MessageStart` and
the stream's `MessageStop`. A request that fails after it began reports before its failure,
with the failure's origin and exchange.

An adapter announces what it learns of a request as it learns it: `ResponseOpened` carries the
identifiers, attempts and status, `TokenUsage` a cumulative snapshot of the request's usage
and `RequestFinished` the request's timing. An adapter the model registry builds folds those
announcements into the report and emits none of them. A consumer reads usage, identifiers and
timing from `Report`.

A request is timed where it is made. An adapter that produces its events ahead of their
consumer, as the tool loop does in a task of its own, announces `RequestFinished` when the
provider answers or fails, so the timing excludes the tools that run afterwards and the time
the consumer takes to read. An adapter whose events the consumer's reads draw from the
provider announces no timing, and the registry times the request to the read that ends it.

A durable conversation turn holds its request's report before its `MessageStop`. A turn that
a background response completes is timed from the step that created the response to the step
that retrieved it complete. Those steps may run in different processes, so the timing is the
difference of their wall times on the adapter's clock, and the pending checkpoint carries the
start. The adapter sees such a response only by polling, so the whole time is one phase
outside model processing.

A failure raised after a request has reported and before the next request begins, as a
tool's is, carries that request's identifiers and adds no report.

## Media and embedding

`MediaRenderResult::report` is the report of the provider work that produced the assets. Its
usage states the tokens and the charge the provider reports and is otherwise empty. A remote
job's report names the job as the exchange's request identifier, and its timing ends when the
job reaches a terminal state, before its outputs are downloaded.

`EmbeddingAdapter::embed` returns `Embedded`: the vectors and the call's report. An embedding
call writes no tokens, so an adapter that knows what it read reports `output_tokens` as zero.

## Count

`count_tokens` takes the request the call would send and returns the `Usage` the adapter can
state before the call: the input tokens the provider's counting gives, or the adapter's
estimate where the provider has none to ask.

## Cost

`PriceCatalogue::cost(report)` is the cost of one provider request. The provider's charge in
`usage.cost` takes precedence. Otherwise the price keyed by the report's provider and model
applies to its usage, as [observation and accounting](observability.md) states.
`PriceCatalogue::total(reports)` prices each request on its own and adds the results. A total
is unknown where any request's cost is.

## Spend

```rust
pub struct Reservation {
    pub id: String,
    pub node: String,
    pub estimate: Usage,
}
```

A `Reservation` is spend an application set aside for one model call before the call is made.
Its `estimate` is a `Usage`: the input tokens counted for the call and, where the call writes
tokens, the most it may write. [`battersea_kit::Host`](kits.md) has the two operations every
kit's nodes call. `reserve(state, node, estimate)` returns the reservation or refuses it, and
`settle(state, reservation, usage)` settles it with the usage the call's reports state.

`Price::ceiling(estimate, requests)` is the most a call of that estimate may cost in
`requests` provider requests. An estimate that leaves out a figure the price charges for has
no ceiling. The accounting `Ledger` admits a call at that ceiling under the reservation's
`id` and settles it with the cost of the call's reports, as
[observation and accounting](observability.md) states.

## Verification

| Clause | Distinguishing proof |
|---|---|
| One report | The mock chat adapter, the mock embedding adapter and the mock media generator each return a report with an accepted exchange and timing on the adapter's clock |
| Chat requests | A scripted call with one tool round carries two reports, one before the tool call and one before the stop; the conversation kit records both and sums their usage |
| Announcements | A registry-built adapter's stream carries no `ResponseOpened`, `TokenUsage` or `RequestFinished` event |
| Request timing | A tool loop that makes two requests and runs a tool before its consumer reads an event reports each request's own start, finish and duration, whether the second request completes or fails |
| Success and failure | A chat request that fails after it began reports before its failure with the failure's origin and exchange, and a successful request of the same adapter reports the same origin; an embedding call's report, its timeout and its adapter's own failure name one origin; a media retrieval that succeeds reports the origin of the retrieval that failed |
| Registry | An embedding adapter the registry builds fails as `timeout` when the host's clock passes the backend's deadline, in `embed` and in `count_tokens` |
| Timing | Poll and retry waits recorded as phases outside model processing leave `model_processing_ms` absent; a call without phases counts its whole time |
| Usage sum | A sum holds the figures any call reports and no cost across two currencies |
| Count | The mock chat, mock embedding and local embedding adapters return their counts as `Usage` |
| Background turn | A turn retrieved complete 60s after its response was created reports those 60s, with no model processing time |
| Failure between requests | A tool's failure after its request reported carries the request's identifiers, and the request reports once |
| Media job | A remote job's timing ends before its outputs are retrieved, and repeated retrieval returns the same report |
| Cost | One catalogue prices a chat report, an embedding report and a media report; a provider's charge precedes the catalogue; tool rounds total with each request's charge and rounding |
| Spend | The conversation kit and the embedding kit reserve with a `Usage` estimate and settle with the usage reported; the embedding kit settles with the count where the report states no tokens, and with no usage where the call failed |
| Ledger | The ledger admits a reservation at the ceiling of its estimate and settles it with the total cost of the call's reports; an estimate without an output figure has a ceiling only under a price that charges nothing for output |
