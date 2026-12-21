//! Copyright (c) Scott A Dixon
//!
//! Passes: the kinds of work a coordinator assigns.
use crate::{
    policy::DuePolicy,
    record::{Digest, PassName},
};
use std::{sync::Arc, time::Duration};

/// What one assignment of a pass covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    /// Each subject is a unit. An assignment leases up to `batch` due subjects of one scope.
    Map { batch: usize },
    /// Each scope is a unit. With an `input` pass, the scope is assigned only when every
    /// entry of that pass in the scope is done, and its content digest is the digest of
    /// their outputs.
    Reduce { input: Option<PassName> },
}

/// A pass's limits on the assignments open at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bounds {
    pub runs: Option<u32>,
    pub runs_per_scope: Option<u32>,
}

/// A named kind of work.
#[derive(Debug, Clone)]
pub struct Pass {
    pub name: PassName,
    pub shape: Shape,
    /// When work is due. Without a policy, an entry is due only when the application makes it
    /// due.
    pub due: Option<Arc<dyn DuePolicy>>,
    /// The digest of what produces the pass's outputs, when the coordinator opens.
    pub recipe: Digest,
    /// A pass of greater priority is assigned first.
    pub priority: u32,
    pub bounds: Bounds,
    /// How long an assignment's lease lasts. Without a lease, an assignment ends only when
    /// its run does.
    pub lease: Option<Duration>,
    /// The claims after which a released entry is failed.
    pub max_attempts: Option<u32>,
}
impl Pass {
    /// A map pass that leases one subject to each assignment.
    pub fn map(name: impl Into<PassName>, recipe: Digest) -> Self {
        Self::new(name.into(), Shape::Map { batch: 1 }, recipe)
    }
    /// A reduce pass over each scope.
    pub fn reduce(name: impl Into<PassName>, recipe: Digest) -> Self {
        Self::new(name.into(), Shape::Reduce { input: None }, recipe)
    }
    fn new(name: PassName, shape: Shape, recipe: Digest) -> Self {
        Self {
            name,
            shape,
            due: None,
            recipe,
            priority: 0,
            bounds: Bounds::default(),
            lease: None,
            max_attempts: None,
        }
    }
    /// This map pass, leasing up to `batch` subjects of one scope to each assignment.
    pub fn batch(mut self, batch: usize) -> Self {
        self.shape = Shape::Map { batch };
        self
    }
    /// This reduce pass, reducing the outputs of `input`.
    pub fn over(mut self, input: impl Into<PassName>) -> Self {
        self.shape = Shape::Reduce {
            input: Some(input.into()),
        };
        self
    }
    pub fn due(mut self, policy: impl DuePolicy + 'static) -> Self {
        self.due = Some(Arc::new(policy));
        self
    }
    pub fn priority(mut self, priority: u32) -> Self {
        self.priority = priority;
        self
    }
    pub fn bounds(mut self, bounds: Bounds) -> Self {
        self.bounds = bounds;
        self
    }
    pub fn lease(mut self, lease: Duration) -> Self {
        self.lease = Some(lease);
        self
    }
    pub fn max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = Some(max_attempts);
        self
    }
}
