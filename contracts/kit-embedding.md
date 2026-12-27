# Embedding kit

Status: implemented; designed in [#145](https://github.com/thirtytwobits/battersea/issues/145). Built
to the [kit contract](kits.md).

The embedding kit is the node set that turns an application's texts into vectors and finds the
stored vectors nearest a query. Its handlers reach the application's texts, embedding model,
spend and vector store through `Port`, and the [work coordinator](work.md) decides which
texts are due. The application keeps its documents, its storage and its index; the kit never
names them.

## Parts

| Part | Form |
|---|---|
| Crate | `battersea-kit-embedding`, kit name `embedding` |
| Descriptor | `pub const KIT: battersea_kit::Kit` |
| Definitions | `MANIFEST` at `src/nodes.yaml`; `register_token_types(registry, &Options { extension_schema })` |
| Handlers | `register_handlers<H: Port>` |
| Port | `pub trait Port: battersea_kit::Host` |
| Reference host | `impl Port for battersea_kit::ReferenceHost<reference::State>` |
| Pass | `pass::pass`, on the [work coordinator](work.md) |
| Conformance | `conformance::run`, behind the `conformance` feature |
| Example host | `examples/kits`, each scope's vectors in a file |

The kit has no editor package. Every parameter uses a built-in editor.

## Names

Handler ids are `embedding.*`, token types `embedding.*` and class names `Embedding*`. The kit
references `prompt.fragment` and `chat.raw` from the shared vocabulary.

| Class | Handler id | Kind | Behaviour |
|---|---|---|---|
| `EmbeddingSource` | `embedding.source` | source | Emits the texts of the subjects that the activation's `assignment` leases, as `embedding.items` |
| `EmbeddingQuery` | `embedding.query` | source | Emits the activation's `query` value as `prompt.fragment` |
| `EmbeddingEmbed` | `embedding.embed` | inline | Embeds each text it receives through the port's adapter and emits `embedding.vectors` |
| `EmbeddingOutput` | `embedding.output` | sink | Stages each vector against its assignment and for the application to commit |
| `EmbeddingNearest` | `embedding.nearest` | inline | Emits the stored subjects nearest the query vector, as `embedding.neighbours` |

## Types

Each record carries the application's extension at `extension`. The reference host's extension
schema is `true`.

| Token type | Record |
|---|---|
| `embedding.items` | `Items<X>`: `assignment`, and `items` as `Item<X>` values of `subject`, `text`, `extension` |
| `embedding.vectors` | `Vectors<X>`: `model` as `battersea_model::EmbeddingModel`, `assignment`, and `embeddings` as `Embedding<X>` values of `subject`, `vector`, `extension` |
| `embedding.neighbours` | `Vec<Neighbour<X>>`: `subject`, `distance`, `extension`, the nearest first |

A text that names no subject is a query: its `subject` and the `assignment` of its batch are
absent. A vector carries the `subject` and the `extension` of the item it was made from.

Port records that are not tokens: `Stored<X>` (`subject`, `model`, `vector`, `extension`). A
reservation is the `battersea_model::Reservation` that [the call report](call-report.md)
states.

`distance(a, b)` is the cosine distance of two vectors: 0 where they point the same way, 1
where they are orthogonal and 2 where they are opposed. A vector with no length has no
direction; its distance from any vector is 1.

## Port

```rust
pub trait Port: battersea_kit::Host {
    type Extension: Serialize + DeserializeOwned + Clone + Default + Send + Sync;
    fn run_state(state: &mut Self::State) -> &mut RunState<Self::Extension>;

    // Texts
    async fn items(&self, state: &Self::State, scope: &ScopeId, subjects: &[SubjectId]) -> Result<Vec<Item<Self::Extension>>, Error>;

    // Calls
    fn embedder(&self, state: &Self::State, node: &str) -> Result<Arc<dyn EmbeddingAdapter>, Error>;

    // Vectors
    async fn stage(&self, state: &mut Self::State, vector: Stored<Self::Extension>) -> Result<(), Error>;
    async fn nearest(&self, state: &Self::State, scope: &ScopeId, model: &EmbeddingModel, vector: &[f32], limit: usize) -> Result<Vec<Neighbour<Self::Extension>>, Error>;
}
```

`items` returns one item for each subject in the order given; a subject the application holds
no text for is `embedding.unknown_subject`. `embedder` is the
[embedding adapter](embeddings.md) the node calls. The coordinator and spend are
[`battersea_kit::Host`](kits.md)'s: `work` returns the coordinator that holds the kit's pass.

The embed node calls `reserve` to set spend aside for one call to the adapter, estimated as
the input tokens the adapter's `count_tokens` gives for the call's texts; a refusal is
`kit.spend_refused` and the call is not made. It calls `settle` with the usage the call's
[report](call-report.md) states. A figure the report leaves out is the estimate's, and a call
that failed settles with no usage. The application prices a call from that usage.

`stage` holds a vector in the run. A scope holds one vector for each subject: a committed
vector replaces the subject's earlier vector, whatever model made the earlier one. `nearest`
returns the committed vectors of the scope that `model` made, each with its `distance` from
`vector`, at most `limit` of them. A vector stored under another `EmbeddingModel` is never
compared with the query.

`RunState<X>` declares `STATE_VERSION`, the version of a run's serialised form. It holds the
run's `scope`, the vectors the run has staged and its open reservations. The application
includes it in its versioned host state, and resume refuses another version.

The kit never commits a vector. Staged vectors become committed when the application's
durable commit of the activation succeeds; a failed or cancelled activation leaves them
uncommitted.

## Nodes

`EmbeddingSource` reads the activation's `assignment` value and the assignment it names from
the coordinator. An assignment that is not open, is of another pass or is of another scope
than the run's is `embedding.unknown_assignment`. The source asks the port for the texts of
the subjects the assignment leases, renders each through the formatter of its `items` port
and emits them with the assignment's identity.

`EmbeddingEmbed` accepts `embedding.items`, or a `prompt.fragment` or `chat.raw` text as one
item without a subject. It calls the adapter in batches of at most the adapter's
`batch_limit`, in the order of the items, and checks each result with `check_embeddings`.
Each batch is counted and reserved before its call and settled after it. A failed count or
call is `embedding.provider_failed`, with the adapter's failure as its cause. Cancelling the
activation stops the node between batches. The node emits one `embedding.vectors` token
holding every vector under the adapter's `EmbeddingModel`.

`EmbeddingOutput` stages vectors against their assignment. A token without an assignment, or
a vector whose subject the assignment does not lease, is `embedding.unknown_assignment`; a
vector without a subject is `embedding.unknown_subject`. The sink checks every vector before
it stages any, so a refused token stages nothing. For each vector it stages the entry with the
coordinator, with `pass::output_digest(model, vector)` as the output, and stages the vector
through the port.

`EmbeddingNearest` takes a token holding one vector; any other count is
`embedding.invalid_query`. It asks the port for the neighbours of that vector in the run's
scope under the token's model, orders them by distance and then by subject, and emits at most
`limit` of them. `limit` defaults to 10.

Each inline node and the sink has a `failure` port.

## Pass

`pass::pass(recipe, batch)` is the map pass `embedding.embed`: one entry for each subject, due
when the subject's text changes, with at most `batch` entries in an assignment.
`pass::subject(scope, id, text)` is the subject the application reports to
`Coordinator::subject_changed`; its digest is the digest of the text. `recipe` is the
application's digest of what decides a vector besides its text, such as the embedding model's
identity and the [recipe digest](execution.md) of the embedding flow. A changed recipe makes
every done entry stale. The application reports a subject it deletes to
[`Coordinator::subject_removed`](work.md#coordinator) and deletes the subject's vectors. A run
that read the subject before its removal is refused at `EmbeddingOutput`; once the run is
abandoned, the assignment's other subjects are due again.

The application starts the embedding flow for an assignment with the assignment's identity as
the activation's `assignment` value, on a run whose scope is the assignment's. It reports
`Outcome::Committed` to `Coordinator::assignment_ended` once its durable commit of the run
succeeds and `Outcome::Abandoned` otherwise. An abandoned assignment's subjects are due
again.

## Reference host

`reference::State` holds each scope's texts and vectors, staged vectors by run and a
`reference::LetterEmbedder`. `reference::host` builds the [reference host](kits.md) with
`reference::passes()`, the kit's pass with a batch of eight. The reference host commits a run's
staged vectors when its activation completes, without durability.

`LetterEmbedder::new(dimension, clock)` is a deterministic adapter whose vectors can be worked
out by hand: component `i` counts the bytes of the text whose value modulo `dimension` is `i`,
and each byte is one token. Its model is `reference`, `letters-N`. `with_limit` sets its
`batch_limit`, `fail` makes every call to `embed` fail and `fail_counts` makes every token
count fail. Its reports state the tokens it counts; `report_overhead` adds tokens to that
figure and `report_nothing` leaves the usage empty.

## Model-facing text

The manifest holds two formatter blocks, each rendering a text as itself: `embedding.item`,
which `EmbeddingSource.items` references, and `embedding.query`, which `EmbeddingQuery.text`
references. An application whose model expects a prefix on passages or on queries replaces
the block in a manifest it lists after the kit's.

## Conformance

Cases seed the application's texts and vectors through `conformance::Probe`, a trait behind
the `conformance` feature that a host implements for the suite beside `Port`. Both hosts
embed through a `LetterEmbedder` of four components. The suite leases entries and reads them through the
port's coordinator.

| Case | Proves |
|---|---|
| `map` | The leased subjects are read, embedded in one call, staged against the assignment and committed on completion; the reservation is settled with the usage the call's report states |
| `replace` | A committed vector replaces the subject's vector made under another model |
| `unknown-subject` | A leased subject without text fails the run with `embedding.unknown_subject`; nothing is reserved |
| `unknown-assignment` | An assignment that is not open fails the run with `embedding.unknown_assignment` |
| `nearest` | Neighbours are in order of distance within `limit`; a vector equal to the query under another model identity is absent |
| `empty` | A scope without vectors yields no neighbours |

The example host `examples/kits` keeps vectors in files under a directory it owns, one file
per scope, and runs the suite against them. Its standalone run embeds through the providers' mock, built by
the `ProviderRegistry` from an `EmbeddingBackendConfig`.

## Boundary

Battersea owns the embedding nodes and the pass over the port. Applications keep their
documents, the splitting of a document into subjects, vector storage and its index, pricing
and durable commits.

## Verification

| Clause | Distinguishing proof |
|---|---|
| Names | `KIT.check` passes; a handler id outside `embedding` is refused |
| Map pass | A run embeds the subjects its assignment leases; their entries are done only after the application reports the run committed |
| Failure | A run whose adapter fails commits no vector and settles its reservation with no usage; abandoning the assignment yields the same subjects again |
| Token count | A run whose adapter cannot count its tokens fails with `embedding.provider_failed`; nothing is reserved, embedded or staged |
| Change | A subject whose text is unchanged is not assigned again; one whose text changed is |
| Batching | Five texts through an adapter with a limit of two make calls of two, two and one, each reserved and settled with its own token count; the vectors keep the items' order |
| Spend | A refused reservation makes no call and commits nothing |
| Reported usage | A call whose report states more tokens than the count is settled with the report's; a call whose report states none is settled with the count |
| Staging | A staged vector reaches the store on completion and not before |
| Output | A token without an assignment, with one that is not open, or holding a subject the assignment does not lease stages nothing |
| Scope | The source refuses an assignment of another scope than the run's |
| Nearest | Subjects are ordered by distance, then by subject; another model's vectors and another scope's are absent; `limit` bounds the result |
| Query | A query token holding several vectors is refused |
| Model-facing text | `model_facing_text` has the two blocks and the two references; replacing the item block changes the text the adapter embeds |
| Extension | Token types embed the application's extension schema; a vector carries its item's extension to the store |
| Run state | `RunState` round-trips through its versioned form and refuses another version |
| Conformance | The suite reaches a host through `Port` and `Probe` only; it passes on the reference host and the file-backed example; a port that compares another model's vectors fails with `nearest` named |
