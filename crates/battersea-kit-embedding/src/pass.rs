//! Copyright (c) Scott A Dixon
//!
//! Embedding as a pass of the work coordinator the port holds. A scope is what the
//! application searches as one; its subjects are the texts it embeds.
use crate::codes;
use battersea_model::EmbeddingModel;
use battersea_runtime::ExecutionError;
use battersea_work::{Digest, EntryKey, OnChange, Pass, ScopeId, Subject, SubjectId};

/// The embedding pass: a map pass with one entry for each subject.
pub const PASS: &str = "embedding.embed";

/// The embedding pass under `recipe`, leasing up to `batch` subjects of one scope to each
/// assignment. A subject is due when its text or the recipe changes.
pub fn pass(recipe: Digest, batch: usize) -> Pass {
    Pass::map(PASS, recipe).batch(batch).due(OnChange)
}

/// `id` in `scope` with the content digest of `text`, for the coordinator's
/// `subject_changed`.
pub fn subject(scope: &ScopeId, id: &SubjectId, text: &str) -> Subject {
    Subject {
        scope: scope.clone(),
        id: id.clone(),
        digest: Digest::of([text]),
    }
}

/// The embedding entry of `subject` in `scope`.
pub fn entry(scope: &ScopeId, subject: &SubjectId) -> EntryKey {
    EntryKey::subject(PASS, scope.clone(), subject.clone())
}

/// The digest a vector is staged under: the model that made it and its components.
pub fn output_digest(model: &EmbeddingModel, vector: &[f32]) -> Digest {
    let components: Vec<u8> = vector
        .iter()
        .flat_map(|component| component.to_le_bytes())
        .collect();
    Digest::of([
        model.provider.as_bytes(),
        model.id.as_bytes(),
        components.as_slice(),
    ])
}

/// A coordinator's refusal as the host's error: an assignment that is not open, or that does
/// not lease the entry, is `embedding.unknown_assignment`; any other is an internal error.
pub(crate) fn refused<E: ExecutionError>(error: battersea_work::Error) -> E {
    match error.code {
        battersea_work::codes::UNKNOWN_ASSIGNMENT | battersea_work::codes::NOT_ASSIGNED => {
            E::invalid_request(codes::UNKNOWN_ASSIGNMENT, error.failure)
        }
        _ => E::internal(error.failure),
    }
}
