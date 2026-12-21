# Embeddings

Status: proposed; designed in [#134](https://github.com/thirtytwobits/battersea/issues/134).

An embedding adapter turns a batch of texts into one vector for each text.

## Parts

| Part | Form |
|---|---|
| Interface | `battersea_model::EmbeddingAdapter`, `EmbeddingModel` and `check_embeddings` |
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
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, Failure>;
}
```

`embed` returns one vector for each text, in the order given. Each vector has `dimension`
components and every component is finite. The same text gives the same vector on every call,
whatever batch it is in. An empty batch returns no vectors.

`model` names the provider that runs the model, the model's identifier as that provider names
it and the dimension of its vectors. A host stores the `EmbeddingModel` beside the vectors it
keeps: vectors stored under another `EmbeddingModel` came from another model and are not
comparable with new ones.

`check_embeddings(model, texts, vectors)` checks a batch against those rules. An adapter
checks its result before returning it; a batch that fails is an `invalid_response` failure of
the model's provider.

## Mock provider

`MockEmbeddingAdapter::new(dimension)` derives each vector from a hash of its text, so the
same text gives the same vector in every process. Its vectors are of unit length and carry no
meaning: two texts that mean the same are no closer than two that do not. Its model is
`mock`, `mock-hash-1`. A dimension of zero is refused as `invalid_request`.

## Local provider

`LocalEmbeddingAdapter` runs a [Model2Vec](https://github.com/MinishLab/model2vec-rs) static
embedding model in the host's process. It makes no network call and takes no credential.

`LocalEmbeddingAdapter::open(directory)` reads `config.json`, `tokenizer.json` and
`model.safetensors` from a directory the host supplies; `from_bytes(config, tokenizer,
weights)` takes their contents. Battersea ships no model and fetches none: the host obtains
the files and decides where they are kept. A file that cannot be read, or a model that cannot
be loaded, is refused as `invalid_request`.

Its model is `local`, with the identifier `sha256:` followed by the SHA-256 of the three
files, so other files are another model. The dimension is the model's own.

A text's vector is the mean of its tokens' vectors, weighted where the model carries
weights, and scaled to unit length unless the model's `config.json` sets `normalize` to
false. A text with no token of the model's vocabulary has the zero vector.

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
| Determinism | The local provider returns the same vector for the same text on every call, from another adapter over the same files and in another batch |
| Identity | Changed weights change the local model's identifier and its vectors |
| Refusal | A missing file and unloadable weights are refused as `invalid_request` |
