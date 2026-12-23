//! Copyright (c) Scott A Dixon
//!
//! The error the runtime, a handler and a host raise.
use crate::{Failure, RecoverableNodeFailure};

/// How an error ends the work that raised it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorClass {
    /// The request cannot be carried out.
    InvalidRequest,
    /// A fault in the runtime, a handler or the host.
    Internal,
    /// The activation was cancelled.
    Cancelled,
    /// The activation stopped before an outcome was decided.
    Interrupted,
}
impl ErrorClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Internal => "internal",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Debug, Clone)]
struct Parts {
    class: ErrorClass,
    reason: Option<&'static str>,
    failure: Failure,
    recoverable: bool,
}

/// An error of the runtime, a handler or a host: a class, the code naming a refusal and the
/// failure.
///
/// Each refusal names its failure with a `reason` from [`error_codes`](crate::error_codes),
/// or with the code of the handler or host that refuses; the message is for people.
/// [`internal`](Self::internal) reports a fault and carries no reason.
#[derive(Debug, Clone)]
pub struct Error(Box<Parts>);
impl Error {
    fn new(class: ErrorClass, reason: Option<&'static str>, failure: impl Into<Failure>) -> Self {
        Self(Box::new(Parts {
            class,
            reason,
            failure: failure.into(),
            recoverable: false,
        }))
    }
    /// The request cannot be carried out.
    pub fn invalid_request(reason: &'static str, failure: impl Into<Failure>) -> Self {
        Self::new(ErrorClass::InvalidRequest, Some(reason), failure)
    }
    /// A node refusal whose external effects have settled, so the node's `emit` or `skip`
    /// failure policy applies to it. `code` is the handler's own: a code from
    /// [`error_codes`](crate::error_codes) keeps its control outcome.
    pub fn recoverable(code: &'static str, failure: impl Into<Failure>) -> Self {
        let mut error = Self::invalid_request(code, failure);
        error.0.recoverable = true;
        error
    }
    /// A fault in the runtime, a handler or the host.
    pub fn internal(failure: impl Into<Failure>) -> Self {
        Self::new(ErrorClass::Internal, None, failure)
    }
    /// The activation was cancelled.
    pub fn cancelled(reason: &'static str, failure: impl Into<Failure>) -> Self {
        Self::new(ErrorClass::Cancelled, Some(reason), failure)
    }
    /// The activation stopped before an outcome was decided.
    pub fn interrupted(reason: &'static str, failure: impl Into<Failure>) -> Self {
        Self::new(ErrorClass::Interrupted, Some(reason), failure)
    }
    pub fn class(&self) -> ErrorClass {
        self.0.class
    }
    /// The class as records spell it.
    pub fn code(&self) -> &'static str {
        self.0.class.as_str()
    }
    /// The reason the error was raised with; `None` for an [`internal`](Self::internal) fault.
    pub fn reason_code(&self) -> Option<&'static str> {
        self.0.reason
    }
    /// What failed, complete. A constructor given text holds a failure of kind `runtime`.
    pub fn failure(&self) -> &Failure {
        &self.0.failure
    }
    pub fn message(&self) -> &str {
        &self.0.failure.message
    }
    /// The classified failure of an error raised with [`recoverable`](Self::recoverable).
    pub fn recoverable_node_failure(&self) -> Option<RecoverableNodeFailure> {
        let reason = self.0.reason?;
        self.0.recoverable.then(|| RecoverableNodeFailure {
            code: reason.into(),
            failure: self.0.failure.clone(),
        })
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.0.failure)
    }
}
impl std::error::Error for Error {}
