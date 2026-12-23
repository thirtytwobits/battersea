//! The clauses of `contracts/embeddings.md` on the mock and the local provider.
use battersea_model::{
    Clock, DispatchState, EmbeddingBackendConfig, EmbeddingProvider, ErrorKind, Failure,
    ManualClock, Origin, ProviderRegistry, Usage,
};
use battersea_providers::embedding::*;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

fn clock() -> Arc<dyn Clock> {
    Arc::new(ManualClock::new(0))
}

/// The adapter a registry builds for the backend `library` of `provider` with `options`.
fn built(
    provider: EmbeddingProvider,
    options: Value,
    clock: Arc<dyn Clock>,
) -> Result<Arc<dyn EmbeddingAdapter>, Failure> {
    bounded(provider, options, None, clock)
}

/// The adapter [`built`] builds, with the deadline `timeout_ms` on each of its calls.
fn bounded(
    provider: EmbeddingProvider,
    options: Value,
    timeout_ms: Option<u64>,
    clock: Arc<dyn Clock>,
) -> Result<Arc<dyn EmbeddingAdapter>, Failure> {
    let mut registry = ProviderRegistry::default();
    registry.register_embedding("configured", provider)?;
    registry.create_embedding(
        EmbeddingBackendConfig {
            id: "library".into(),
            provider: "configured".into(),
            timeout_ms,
            options: serde_json::from_value(options).unwrap(),
        },
        clock,
    )
}

/// The origin of an `embed` call on the backend [`built`] configures, running `model`.
fn origin(model: &str) -> Origin {
    Origin {
        operation: Some("embed".into()),
        provider: Some("configured".into()),
        backend: Some("library".into()),
        model: Some(model.into()),
    }
}

fn texts(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

fn length(vector: &[f32]) -> f32 {
    vector
        .iter()
        .map(|component| component * component)
        .sum::<f32>()
        .sqrt()
}

#[cfg(feature = "mock")]
mod mock {
    use super::*;

    #[tokio::test]
    async fn the_mock_returns_one_vector_for_each_text_and_the_same_vector_for_the_same_text() {
        let adapter = MockEmbeddingAdapter::new(4, clock()).unwrap();
        assert_eq!(
            adapter.model(),
            &EmbeddingModel {
                provider: "mock".into(),
                id: "mock-hash-1".into(),
                dimension: 4,
            }
        );
        let batch = texts(&["cat", "dog", "cat", ""]);
        let vectors = adapter.embed(&batch).await.unwrap().vectors;
        assert_eq!(vectors.len(), 4);
        assert_eq!(vectors[0], vectors[2]);
        assert_ne!(vectors[0], vectors[1]);
        for vector in &vectors {
            assert_eq!(vector.len(), 4);
            assert!((length(vector) - 1.0).abs() < 1e-5, "{vector:?}");
        }

        // The vector depends on the text alone: another adapter, in any process, returns it.
        let another = MockEmbeddingAdapter::new(4, clock()).unwrap();
        assert_eq!(another.embed(&batch).await.unwrap().vectors, vectors);
        let bits: Vec<u32> = vectors[0]
            .iter()
            .map(|component| component.to_bits())
            .collect();
        assert_eq!(bits, [3204765664, 3204953493, 3205660537, 3199401805]);

        assert_eq!(
            adapter.embed(&[]).await.unwrap().vectors,
            Vec::<Vec<f32>>::new()
        );
    }

    #[tokio::test]
    async fn the_mock_s_dimension_is_the_one_asked_for_and_never_zero() {
        let adapter = MockEmbeddingAdapter::new(384, clock()).unwrap();
        assert_eq!(adapter.model().dimension, 384);
        assert_eq!(
            adapter.embed(&texts(&["cat"])).await.unwrap().vectors[0].len(),
            384
        );
        let refused = MockEmbeddingAdapter::new(0, clock()).err().unwrap();
        assert_eq!(refused.kind, ErrorKind::InvalidRequest);
    }

    #[tokio::test]
    async fn the_mock_estimates_a_token_for_every_four_characters_of_each_text() {
        let adapter = MockEmbeddingAdapter::new(4, clock()).unwrap();
        let count = |batch: &[&str]| {
            let batch = texts(batch);
            let adapter = &adapter;
            async move { adapter.count_tokens(&batch).await.unwrap() }
        };
        assert_eq!(count(&[]).await, Usage::input(0));
        assert_eq!(count(&[""]).await, Usage::input(0));
        assert_eq!(count(&["cat"]).await, Usage::input(1));
        assert_eq!(count(&["the cat"]).await, Usage::input(2));
        // Each text is rounded up on its own.
        assert_eq!(count(&["cat", "the cat", ""]).await, Usage::input(3));
    }

    /// contracts/call-report.md, One report: the mock fills the origin, the exchange, the
    /// usage and the timing.
    #[tokio::test]
    async fn the_mock_reports_its_origin_exchange_usage_and_timing() {
        let provider = MockEmbeddingAdapter::provider;
        // A backend that states no dimension, a dimension of zero or an option the mock
        // does not read is refused.
        for options in [
            json!({}),
            json!({"dimension": 0}),
            json!({"dimension": 4, "other": 1}),
        ] {
            let refused = built(provider(), options, clock()).err().unwrap();
            assert_eq!(refused.kind, ErrorKind::InvalidRequest);
        }
        let clock = Arc::new(ManualClock::new(784_111_777_000));
        let adapter = built(provider(), json!({"dimension": 4}), clock.clone()).unwrap();
        let batch = texts(&["cat", "the cat"]);
        let embedded = adapter.embed(&batch).await.unwrap();
        assert_eq!(embedded.vectors[0].len(), 4);
        let report = embedded.report;
        assert_eq!(report.origin, origin("mock-hash-1"));
        assert_eq!(report.exchange.dispatch, DispatchState::Accepted);
        assert_eq!(report.exchange.attempts, 1);
        // The usage is the adapter's count, and an embedding call writes no tokens.
        assert_eq!(
            report.usage,
            Usage {
                output_tokens: Some(0),
                ..adapter.count_tokens(&batch).await.unwrap()
            }
        );
        assert_eq!(report.usage.input_tokens, Some(3));
        assert_eq!(report.timing.started_at, "1994-11-06T08:49:37+00:00");
        assert_eq!(report.timing.finished_at, report.timing.started_at);
        assert_eq!(report.timing.elapsed_ms, 0);
        // The clock the adapter was given times the report.
        clock.advance(Duration::from_secs(1));
        let later = adapter.embed(&batch).await.unwrap().report;
        assert_eq!(later.timing.started_at, "1994-11-06T08:49:38+00:00");
    }
}

#[cfg(feature = "local-embedding")]
mod local {
    use super::*;
    use std::path::{Path, PathBuf};

    /// The fixture model `generate.py` writes: ten words, four components.
    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/embedding-model")
    }
    fn read(file: &str) -> Vec<u8> {
        std::fs::read(fixture().join(file)).unwrap()
    }

    /// The fixture's vector for the token at `index`, as `generate.py` computes it.
    fn token(index: usize) -> [f64; 4] {
        std::array::from_fn(|component| ((index * (component + 1)) as f64).sin())
    }
    /// The mean of `tokens`' vectors, scaled to unit length.
    fn pooled(tokens: &[usize]) -> Vec<f32> {
        let mut mean = [0.0_f64; 4];
        for index in tokens {
            for (sum, component) in mean.iter_mut().zip(token(*index)) {
                *sum += component / tokens.len() as f64;
            }
        }
        let length = mean
            .iter()
            .map(|component| component * component)
            .sum::<f64>()
            .sqrt();
        mean.iter()
            .map(|component| (component / length) as f32)
            .collect()
    }
    #[tokio::test]
    async fn the_local_model_counts_the_tokens_its_tokeniser_gives_it() {
        let adapter = LocalEmbeddingAdapter::open(fixture(), clock()).unwrap();
        let count = |batch: &[&str]| {
            let batch = texts(batch);
            let adapter = &adapter;
            async move { adapter.count_tokens(&batch).await.unwrap() }
        };
        assert_eq!(count(&[]).await, Usage::input(0));
        assert_eq!(count(&["the cat sat on the mat"]).await, Usage::input(6));
        // A word outside the vocabulary is not pooled, so it is not counted.
        assert_eq!(count(&["the zebra sleeps"]).await, Usage::input(2));
        assert_eq!(
            count(&["The Cat", "", "where is the dog"]).await,
            Usage::input(6)
        );
    }

    fn close(left: &[f32], right: &[f32]) -> bool {
        left.len() == right.len()
            && left
                .iter()
                .zip(right)
                .all(|(left, right)| (left - right).abs() < 1e-5)
    }

    #[tokio::test]
    async fn a_host_embeds_a_batch_of_texts_through_the_local_provider() {
        let adapter = LocalEmbeddingAdapter::open(fixture(), clock()).unwrap();
        let model = adapter.model();
        assert_eq!((model.provider.as_str(), model.dimension), ("local", 4));

        // In the fixture's vocabulary: cat 2, mat 3, dog 4, sat 5, on 6, the 7.
        let batch = texts(&["The cat sat on the mat", "dog", "zzz", ""]);
        let vectors = adapter.embed(&batch).await.unwrap().vectors;
        assert_eq!(vectors.len(), 4);
        assert!(
            close(&vectors[0], &pooled(&[7, 2, 5, 6, 7, 3])),
            "{:?}",
            vectors[0]
        );
        assert!(close(&vectors[1], &pooled(&[4])), "{:?}", vectors[1]);
        assert!((length(&vectors[0]) - 1.0).abs() < 1e-5);
        // A text with no token of the model's vocabulary has the zero vector.
        assert_eq!(vectors[2], [0.0; 4]);
        assert_eq!(vectors[3], [0.0; 4]);
        assert_eq!(
            adapter.embed(&[]).await.unwrap().vectors,
            Vec::<Vec<f32>>::new()
        );
    }

    #[tokio::test]
    async fn the_local_provider_returns_the_same_vector_for_the_same_text_and_model() {
        let adapter = LocalEmbeddingAdapter::open(fixture(), clock()).unwrap();
        let batch = texts(&["where is the cat", "the dog sleeps on a mat"]);
        let first = adapter.embed(&batch).await.unwrap().vectors;
        assert_eq!(adapter.embed(&batch).await.unwrap().vectors, first);

        // Another adapter over the same files is the same model.
        let another = LocalEmbeddingAdapter::from_bytes(
            &read("config.json"),
            &read("tokenizer.json"),
            &read("model.safetensors"),
            clock(),
        )
        .unwrap();
        assert_eq!(another.model(), adapter.model());
        assert_eq!(another.embed(&batch).await.unwrap().vectors, first);

        // A text's vector does not depend on the batch it is in.
        let reversed: Vec<String> = batch.iter().rev().cloned().collect();
        let swapped = adapter.embed(&reversed).await.unwrap().vectors;
        assert_eq!(swapped, [first[1].clone(), first[0].clone()]);
    }

    #[tokio::test]
    async fn the_model_s_identifier_is_the_digest_of_its_files() {
        let adapter = LocalEmbeddingAdapter::open(fixture(), clock()).unwrap();
        let id = adapter.model().id.clone();
        let hex = id.strip_prefix("sha256:").expect("a SHA-256 identifier");
        assert_eq!(hex.len(), 64);
        assert!(hex.bytes().all(|byte| byte.is_ascii_hexdigit()));

        // Other weights are another model, with other vectors for the same text.
        let mut weights = read("model.safetensors");
        let last = weights.len() - 1;
        weights[last] ^= 0x40;
        let other = LocalEmbeddingAdapter::from_bytes(
            &read("config.json"),
            &read("tokenizer.json"),
            &weights,
            clock(),
        )
        .unwrap();
        assert_ne!(other.model().id, id);
        assert_eq!(other.model().dimension, 4);
        let text = texts(&["sleeps"]);
        assert_ne!(
            other.embed(&text).await.unwrap().vectors,
            adapter.embed(&text).await.unwrap().vectors
        );
    }

    /// contracts/call-report.md, One report: the local provider reports the tokens its
    /// model pooled.
    #[tokio::test]
    async fn the_local_provider_reports_the_tokens_it_pooled() {
        let options = json!({"directory": fixture()});
        let adapter = built(LocalEmbeddingAdapter::provider(), options, clock()).unwrap();
        let batch = texts(&["the cat sat on the mat", "the zebra sleeps"]);
        let report = adapter.embed(&batch).await.unwrap().report;
        assert_eq!(report.origin, origin(&adapter.model().id));
        assert_eq!(report.usage.input_tokens, Some(8));
        assert_eq!(report.usage.output_tokens, Some(0));
    }

    /// contracts/embeddings.md, Local provider: the adapter yields to the host after every
    /// 64 texts of a call, so the backend's deadline is observed while the model works.
    #[tokio::test]
    async fn the_local_provider_yields_to_its_backend_s_deadline_while_it_works() {
        let clock = Arc::new(ManualClock::new(0));
        let options = json!({"directory": fixture()});
        let adapter = bounded(
            LocalEmbeddingAdapter::provider(),
            options,
            Some(20),
            clock.clone(),
        )
        .unwrap();
        // Four strides of 64 texts: the adapter yields three times.
        let batch = vec!["the cat".to_owned(); 200];

        // With the clock at rest, both calls complete.
        assert_eq!(adapter.embed(&batch).await.unwrap().vectors.len(), 200);
        assert_eq!(
            adapter.count_tokens(&batch).await.unwrap(),
            Usage::input(400)
        );

        // The first stride ends in a yield. The clock passes the deadline there, and the
        // call fails at its next yield with strides still to work on.
        let mut embedding = adapter.embed(&batch);
        assert!(futures_util::poll!(&mut embedding).is_pending());
        clock.advance(Duration::from_millis(20));
        let failure = embedding.await.unwrap_err();
        assert_eq!(failure.kind, ErrorKind::Timeout);
        assert_eq!(failure.origin.operation.as_deref(), Some("embed"));

        let mut counting = adapter.count_tokens(&batch);
        assert!(futures_util::poll!(&mut counting).is_pending());
        clock.advance(Duration::from_millis(20));
        let failure = counting.await.unwrap_err();
        assert_eq!(failure.kind, ErrorKind::Timeout);
        assert_eq!(failure.origin.operation.as_deref(), Some("count_tokens"));

        // A call of one stride never yields: it completes on its first poll.
        let one = vec!["the cat".to_owned(); 64];
        assert!(futures_util::poll!(&mut adapter.embed(&one)).is_ready());
    }

    #[test]
    fn a_model_that_cannot_be_read_or_loaded_is_refused() {
        let missing = LocalEmbeddingAdapter::open(fixture().join("absent"), clock())
            .err()
            .unwrap();
        assert_eq!(missing.kind, ErrorKind::InvalidRequest);
        assert!(missing.to_string().contains("config.json"), "{missing}");

        let unloadable = LocalEmbeddingAdapter::from_bytes(
            &read("config.json"),
            &read("tokenizer.json"),
            b"",
            clock(),
        )
        .err()
        .unwrap();
        assert_eq!(unloadable.kind, ErrorKind::InvalidRequest);
        assert!(
            unloadable.to_string().contains("cannot be loaded"),
            "{unloadable}"
        );
    }
}
