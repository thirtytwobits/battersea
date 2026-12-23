# Embeddings

Status: implemented; designed in [#134](https://github.com/thirtytwobits/battersea/issues/134).

An embedding adapter turns a batch of texts into one vector for each text.

## Parts

| Part | Form |
|---|---|
| Interface | `battersea_model::EmbeddingAdapter`, `EmbeddingModel`, `Embedded` and `check_embeddings` |
| Registry | `ProviderRegistry::register_embedding` and `create_embedding`, with `EmbeddingProvider` and `EmbeddingBackendConfig` |
| Mock provider | `battersea_providers::embedding::MockEmbeddingAdapter`, behind the `mock` feature |
| Local provider | `battersea_providers::embedding::LocalEmbeddingAdapter`, behind the `local-embedding` feature |

## Interface

```rust
pub struct EmbeddingModel {
    pub provider: String,
    pub id: String,
    pub dimension: usize,
}

pub trait EmbeddingAdapter: Send + Sync {
    fn model(&self) -> &EmbeddingModel;
    fn batch_limit(&self) -> Option<usize> { None }
    async fn count_tokens(&self, texts: &[String]) -> Result<Usage, Failure>;
    async fn embed(&self, texts: &[String]) -> Result<Embedded, Failure>;
}

pub struct Embedded {
    pub vectors: Vec<Vec<f32>>,
    pub report: CallReport,
}
```

`embed` returns one vector for each text, in the order given, and the call's
[report](call-report.md). Each vector has `dimension`
components and every component is finite. The same text gives the same vector on every call,
whatever batch it is in. An empty batch returns no vectors.

`batch_limit` is the most texts one call to `embed` takes; `None` is unbounded. A caller with
more texts makes several calls.

`count_tokens` states, as the `input_tokens` of a `Usage`, the tokens the model reads for a
batch: the count the provider's tokeniser gives, or the adapter's estimate where the provider
has none to ask. A caller reads it to budget a call before making it.

`model` names the provider that runs the model, the model's identifier as that provider names
it and the dimension of its vectors. A host stores the `EmbeddingModel` beside the vectors it
keeps: vectors stored under another `EmbeddingModel` came from another model and are not
comparable with new ones.

`check_embeddings(model, texts, vectors)` checks a batch against those rules. An adapter
checks its result before returning it; a batch that fails is an `invalid_response` failure of
the model's provider.

## Registry

```rust
pub struct EmbeddingBackendConfig {
    pub id: String,
    pub provider: String,
    pub timeout_ms: Option<u64>,
    pub options: BTreeMap<String, Value>,
}
```

A host registers an `EmbeddingProvider` under a provider identifier with
`ProviderRegistry::register_embedding`, and `create_embedding(backend, clock)` builds the
backend's adapter. An unregistered provider, a blank backend identifier and a deadline of
zero are refused as `invalid_request`. `options` holds what the provider needs to open its
model, and each provider states the options it reads.

`timeout_ms` bounds each `embed` and `count_tokens` call of the adapter on `clock`. A call
that outlasts the deadline fails as `timeout`. Each report and failure of the adapter names
the operation, the backend's provider and identifier and the model's identifier, as
[the call report](call-report.md) states.

## Mock provider

`MockEmbeddingAdapter::provider()` is the mock's registration, and its backend states the
option `dimension`. `MockEmbeddingAdapter::new(dimension, clock)` derives each vector from a hash of its text, so
the same text gives the same vector in every process. Its vectors are of unit length and carry no
meaning: two texts that mean the same are no closer than two that do not. Its model is
`mock`, `mock-hash-1`. A dimension of zero is refused as `invalid_request`. Its token count
is an estimate: a quarter of each text's characters, rounded up. Its report states that
estimate as read, and `clock` times it.

## Local provider

`LocalEmbeddingAdapter` runs a [Model2Vec](https://github.com/MinishLab/model2vec-rs) static
embedding model in the host's process. It makes no network call and takes no credential.
The adapter yields to the host after every 64 texts of a call, so a backend's deadline is
observed while the model works.

`LocalEmbeddingAdapter::provider()` is the local provider's registration, and its backend
states the option `directory`. `LocalEmbeddingAdapter::open(directory, clock)` reads `config.json`, `tokenizer.json` and
`model.safetensors` from a directory the host supplies; `from_bytes(config, tokenizer,
weights, clock)` takes their contents. `clock` times the adapter's reports. Battersea ships no model and fetches none: the host obtains
the files and decides where they are kept. A file that cannot be read, or a model that cannot
be loaded, is refused as `invalid_request`.

Its model is `local`, with the identifier `sha256:` followed by the SHA-256 of the three
files, so other files are another model. The dimension is the model's own.

A text's vector is the mean of its tokens' vectors, weighted where the model carries
weights, and scaled to unit length unless the model's `config.json` sets `normalize` to
false. A text with no token of the model's vocabulary has the zero vector.

Its token count is the number of tokens it pools: each text through the model's tokeniser, cut
to the model's maximum length, without the words its vocabulary does not hold. Its report
states the same number as read.

## Boundary

Battersea owns the interface, the mock and the local provider. Applications keep the model's
files, the vectors, the index over them and the record of the `EmbeddingModel` each vector
came from.

## Verification

| Clause | Distinguishing proof |
|---|---|
| Batch | `check_embeddings` refuses a batch with a missing vector, a vector of another dimension or a component that is not finite |
| Mock | The mock returns one vector for each text, the same vector for the same text from any adapter, and another for another text |
| Local | The local provider embeds a batch from the fixture model's files; each vector is the unit-length mean of its tokens' vectors |
| Token count | The mock counts a token for every four characters of each text; the local provider counts the fixture tokeniser's tokens and leaves out a word outside the vocabulary |
| Determinism | The local provider returns the same vector for the same text on every call, from another adapter over the same files and in another batch |
| Identity | Changed weights change the local model's identifier and its vectors |
| Report | The mock reports an accepted exchange, its estimate as read and timing on its clock; the local provider reports the tokens it pooled |
| Registry | An adapter the registry builds fails an `embed` and a count that outlast the backend's deadline as `timeout` when the host's clock passes it; its report, its timeout and its own failure name the backend's provider and identifier and the model |
| Yielding | A call of the local provider on more than 64 texts fails as `timeout` when the host's clock passes the backend's deadline after the call's first 64 texts; a call on 64 texts completes without yielding |
| Options | The registry builds the mock and the local provider from their backends' options; the mock refuses a backend that states no dimension, a dimension of zero or an option it does not read |
| Refusal | A missing file and unloadable weights are refused as `invalid_request` |
