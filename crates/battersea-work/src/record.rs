//! Copyright (c) Scott A Dixon
//!
//! The coordinator's records. A timestamp is milliseconds since the Unix epoch on the
//! coordinator's clock, and absent where the clock has no Unix time.
use crate::policy::Evidence;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(pub String);
        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl From<&str> for $name {
            fn from(id: &str) -> Self {
                Self(id.into())
            }
        }
        impl From<String> for $name {
            fn from(id: String) -> Self {
                Self(id)
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}
id!(
    /// What subjects belong to, named by the caller.
    ScopeId
);
id!(
    /// A subject, named by the caller and unique within its scope.
    SubjectId
);
id!(
    /// A pass, named by the caller.
    PassName
);
id!(
    /// An assignment, named by the coordinator from its first entry and that entry's count of
    /// claims.
    AssignmentId
);
id!(
    /// An opaque digest of content, of an output or of a recipe. The coordinator compares
    /// digests and never reads one.
    Digest
);
impl Digest {
    /// The lowercase hexadecimal SHA-256 of `parts`, each preceded by its length.
    pub fn of<P: AsRef<[u8]>>(parts: impl IntoIterator<Item = P>) -> Self {
        let mut hasher = Sha256::new();
        for part in parts {
            let part = part.as_ref();
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part);
        }
        Self(base16ct::lower::encode_string(&hasher.finalize()))
    }
}

/// What a piece of work is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Subject {
    pub scope: ScopeId,
    pub id: SubjectId,
    /// The digest of the subject's content.
    pub digest: Digest,
}

/// What an entry is about: a scope under a reduce pass, or one subject under a map pass.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Scope,
    Subject(SubjectId),
}

/// The identity of an entry.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct EntryKey {
    pub pass: PassName,
    pub scope: ScopeId,
    pub unit: Unit,
}
impl EntryKey {
    /// The entry of `subject` in the map pass `pass`.
    pub fn subject(
        pass: impl Into<PassName>,
        scope: impl Into<ScopeId>,
        subject: impl Into<SubjectId>,
    ) -> Self {
        Self {
            pass: pass.into(),
            scope: scope.into(),
            unit: Unit::Subject(subject.into()),
        }
    }
    /// The entry of `scope` in the reduce pass `pass`.
    pub fn scope(pass: impl Into<PassName>, scope: impl Into<ScopeId>) -> Self {
        Self {
            pass: pass.into(),
            scope: scope.into(),
            unit: Unit::Scope,
        }
    }
}

/// Where an entry stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    /// Due, with no output.
    Waiting,
    /// Leased to a run.
    Assigned,
    /// Done under its content digest and recipe.
    Done,
    /// Released after the pass's attempts were spent.
    Failed,
    /// Due again, keeping the output it was last done with.
    Stale,
}

/// What a run spent on one output, in tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Cost {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

/// What an entry was last done under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Done {
    /// The content digest the entry held when it was claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<Digest>,
    pub recipe: Digest,
    /// The digest of the output. The caller keeps the output itself.
    pub output: Digest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    #[serde(default)]
    pub cost: Cost,
}

/// The lease an assigned entry is under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Assigned {
    pub assignment: AssignmentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// The content digest the entry held when it was claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<Digest>,
}

/// The state of one unit in one pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Entry {
    pub key: EntryKey,
    pub state: EntryState,
    /// The unit's content digest as the caller last reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<Digest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<Done>,
    /// The claims since the entry was last done.
    #[serde(default)]
    pub attempts: u32,
    /// Every claim of the entry.
    #[serde(default)]
    pub claims: u64,
    /// Why the entry last became due.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned: Option<Assigned>,
}
impl Entry {
    /// An entry that became due at `at` for `evidence`, never claimed.
    pub fn due(key: EntryKey, digest: Option<Digest>, evidence: Evidence, at: Option<u64>) -> Self {
        Self {
            key,
            state: EntryState::Waiting,
            digest,
            done: None,
            attempts: 0,
            claims: 0,
            evidence: Some(evidence),
            due_at: at,
            assigned: None,
        }
    }
    /// Makes a done or failed entry due: stale where it holds an output, waiting otherwise. A
    /// failed entry's attempts start again. An entry that is due or assigned is left as it
    /// is. Returns whether the entry changed.
    pub fn make_due(&mut self, evidence: Evidence, at: Option<u64>) -> bool {
        match self.state {
            EntryState::Waiting | EntryState::Stale | EntryState::Assigned => false,
            EntryState::Done | EntryState::Failed => {
                if self.state == EntryState::Failed {
                    self.attempts = 0;
                }
                self.state = if self.done.is_some() {
                    EntryState::Stale
                } else {
                    EntryState::Waiting
                };
                self.evidence = Some(evidence);
                self.due_at = at;
                true
            }
        }
    }
    /// Leases a waiting or stale entry to `assignment` and counts the claim. Returns whether
    /// it was claimed.
    pub fn claim(&mut self, assignment: &AssignmentId, at: Option<u64>) -> bool {
        if !matches!(self.state, EntryState::Waiting | EntryState::Stale) {
            return false;
        }
        self.state = EntryState::Assigned;
        self.attempts += 1;
        self.claims += 1;
        self.assigned = Some(Assigned {
            assignment: assignment.clone(),
            at,
            digest: self.digest.clone(),
        });
        true
    }
    /// Makes an assigned entry done with `staged`, under `recipe` and the content digest it
    /// was claimed with.
    pub fn complete(&mut self, staged: &Staged, recipe: &Digest, at: Option<u64>) {
        let claimed = self.assigned.take().and_then(|assigned| assigned.digest);
        self.done = Some(Done {
            digest: claimed,
            recipe: recipe.clone(),
            output: staged.output.clone(),
            at,
            cost: staged.cost,
        });
        self.state = EntryState::Done;
        self.attempts = 0;
    }
    /// Returns an assigned entry from its lease: failed once its attempts reach
    /// `max_attempts`, stale where it holds an output, waiting otherwise.
    pub fn release(&mut self, max_attempts: Option<u32>) {
        self.assigned = None;
        self.state = if max_attempts.is_some_and(|max| self.attempts >= max) {
            EntryState::Failed
        } else if self.done.is_some() {
            EntryState::Stale
        } else {
            EntryState::Waiting
        };
    }
}

/// The entries leased to one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Assignment {
    /// The identity the run receives as an activation value.
    pub id: AssignmentId,
    pub pass: PassName,
    pub scope: ScopeId,
    pub entries: Vec<EntryKey>,
    /// The pass's recipe when the entries were claimed.
    pub recipe: Digest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_at: Option<u64>,
    /// When the lease ends. An assignment without an expiry ends only when its run does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// An output a run staged against its assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Staged {
    pub key: EntryKey,
    /// The digest of the output. The caller keeps the output itself.
    pub output: Digest,
    #[serde(default)]
    pub cost: Cost,
}

/// How an assignment ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Ending {
    /// Whether the run's durable commit succeeded.
    pub committed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// The pass's limit on attempts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
}

/// A pass's entries by state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Counts {
    pub waiting: u64,
    pub assigned: u64,
    pub done: u64,
    pub failed: u64,
    pub stale: u64,
}
impl Counts {
    /// Counts one entry in `state`.
    pub fn count(&mut self, state: EntryState) {
        *match state {
            EntryState::Waiting => &mut self.waiting,
            EntryState::Assigned => &mut self.assigned,
            EntryState::Done => &mut self.done,
            EntryState::Failed => &mut self.failed,
            EntryState::Stale => &mut self.stale,
        } += 1;
    }
}
