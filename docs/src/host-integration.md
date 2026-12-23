# Integrate a host

Your application owns sessions, durable storage, product tools, media, and presentation.
Battersea owns graph validation and generic execution, and the chat loop, compaction and
refinement over your transcript through the [conversation kit](contracts/kit-conversation.md)'s
port. Public packages do not depend on a consuming product.

1. Build a catalogue with your handler IDs, token schemas, parameter schemas, and validators.
2. Implement `ExecutionHost`: its `State` is `battersea_runtime::Run<X>` around your run
   state `X`, and it supplies your handlers, your datatype registry and your event sink. Its
   other methods have defaults; override the ones your catalogue uses, such as logic
   evaluation.
3. Implement `ActivationHost`, overriding acceptance, completion and phase retention where
   you store them.
4. Register handlers and submit a validated flow with finite execution limits.
5. Persist completion before reporting success to the application.

The runtime, your handlers and your host raise `battersea_runtime::Error`: a class, the code
naming a refusal and the [failure](contracts/failures.md). A handler raises a refusal whose
external effects have settled with `Error::recoverable`, and the node's
[failure policy](contracts/execution.md) then applies to it.

An activation pins accepted inputs and revisions. After execution, completion can remain
pending until the application's commit is durable. Recovery reconciles accepted effects;
it must not redispatch accepted provider work. Implement the ports in the
[recovery contract](contracts/recovery.md) before enabling durable execution.

The [runtime guide](runtime.md) explains delivery and ownership. For accounting, bounded
observation, and application ledger responsibilities, read the [observation contract](contracts/observability.md).
Provider retry and dispatch certainty follow the [provider contract](contracts/providers.md).
Bind services through the [declarative provider configuration](providers.md) and retain its
revision with accepted runs.

The standalone editor server demonstrates filesystem documents, activation endpoints, and
durable completion. See [examples](examples.md).
