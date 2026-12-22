# Battersea

Battersea is an embeddable dataflow framework.

[Documentation](https://thirtytwobits.github.io/battersea/) includes the handbook and versioned
Rust and TypeScript API references. See [documentation delivery](docs/README.md) for local builds.

`battersea-flow` provides flow documents, ports, templates, extensible catalogues and pure
graph validation. Its versioned [text source](contracts/text-source.md) round-trips graph data
and editor layout through `dsl::parse_flow_dsl` and `dsl::export_flow_dsl`. Applications register
their handlers, nominal token schemas, parameter schemas and product validators. Each validation
issue carries a stable code: `issue_codes` names Battersea's, and product validators supply their own.
`examples/catalogue` is an independent host application.

`battersea-runtime` supplies node handlers, token and signal scheduling, typed execution events
and the activation lifecycle. Applications supply their state, effects and durable acceptance
through host interfaces. Optional durable execution captures versioned scheduler and host state,
pins accepted inputs, and fences explicit resume and effect resolution. Hosts implement the
storage and commit reconciliation ports described by the [recovery contract](contracts/recovery.md).
Each runtime refusal carries a stable code: `error_codes` names Battersea's, and hosts supply their own.
`battersea-derive` attaches inline manifest metadata to a Rust node type; definitions share the
manifest parser and host registry. The [isolation evaluation](contracts/isolation.md) defines the
requirements for untrusted execution.
`examples/custom-node` runs a separately compiled node without a
product session.

`battersea-model` supplies content-block messages, provider registration, typed errors,
request admission and the shared tool loop. `ToolCode` names the tool runner's refusals.
`battersea-tools` offers a selection of [Clapham](https://github.com/thirtytwobits/clapham)
operations to providers as Model Context Protocol tool records, with their permitted agent
profiles, and runs their calls under the run's verified grant. Remote MCP tools arrive as
operations through Clapham's MCP client. See the [tool contract](contracts/tools.md).
`battersea-ops` contributes Battersea's flow, run, approval and MCP-connection operations to
Clapham over host capabilities the application supplies, for an operator's CLI and an agent
host's MCP server. See the [operations contract](contracts/operations.md). All crates
require Rust 1.95. `battersea-providers` supplies OpenAI, Anthropic,
Google, Runway, Replicate and mock transports through individual Cargo features, and
[embedding](contracts/embeddings.md) adapters: a mock and, behind `local-embedding`, a model
run in the host's process. Text admission accepts
text blocks; provider-native tool continuation retains opaque signed fields.

`battersea-config` composes backend configuration schemas with application schemas.
Its versioned provider configuration binds service identities to registered protocol adapters,
with explicit endpoints, credential references and capabilities. OpenAI Responses and Chat
Completions have separate adapters. See [provider contract](contracts/providers.md) and
`examples/declarative-providers`.
`battersea-nodes` supplies explicit node manifests and generic handlers; it is the generic kit.
`battersea-kit` supplies the kit descriptor, the in-memory reference host and the conformance
harness that [kits](contracts/kits.md) are built on. `battersea-kit-conversation` is the
[conversation kit](contracts/kit-conversation.md): the nodes of a chat loop over an
application's transcript, model, tools and spend, reached through its `Port`.
`battersea-kit-embedding` is the [embedding kit](contracts/kit-embedding.md): the nodes that
embed an application's texts as they change and find the stored vectors nearest a query.
`battersea-work` is the [work coordinator](contracts/work.md): it decides what work is due,
leases it to one run at a time and records what each run committed, over the application's
store. `battersea-guard` scans source against the application's
declared prompt roots. Applications retain their prompts, product tools, storage and asset
ownership.

`examples/backend` runs mock chat, a registered local tool and media generation independently.
Media submission returns either a completed result or a remote job with inspect/poll/cancel/retrieve operations.
[Media job contracts](contracts/media-jobs.md) cover Runway and Replicate, output expiry and signed callbacks.

`@battersea/flow` carries the generated TypeScript contract, JSON Schema, shared fixtures
and token-connection compatibility. Rust types own the contract; `cargo xtask bindings`
generates its distributable forms.

`@battersea/editor` provides an unstyled editor and a separate graph-primitives entry point.
Applications inject document, catalogue, validation and activation services, parameter renderers
and presentation. Dagre and force/geographic layouts load on demand.

`battersea-telemetry` supplies revisioned runtime snapshots and deltas, bounded retention,
content masking, OTLP export, usage accounting and atomic budget reservations. Hosts provide
durable ledger writes and finite request bounds. `@battersea/flow` exports its generated
runtime types and gap-detecting client reducer. [The observation contract](contracts/observability.md)
defines retention, pricing and reconciliation.

`battersea-pianola` supplies roll grammar, lossless port capture, generic assertions and grading.
Hosts register domain assertions and supply their setup, actions and observation timeline.
`examples/editor-server` connects an installed editor to application-owned documents and execution;
its CLI uses the same activation endpoints.

Document inspection reports unsupported versions before interpreting graph fields. Loading
and canonical saving preserve opaque editor namespaces. A flow document declares source order
and finite execution limits; its catalogue declares port modes. The runtime queues ordered
fan-out, applies backpressure and owns cancellable provider pumps. The editor authors
execution policies. See the [execution contract](contracts/execution.md).

Battersea is licensed under the [MIT License](LICENSE).

The backend is a Cargo workspace. TypeScript packages have a separate workspace in `typescript/`.
See [CONTRIBUTING.md](CONTRIBUTING.md) for validation and [RELEASING.md](RELEASING.md) for delivery.
