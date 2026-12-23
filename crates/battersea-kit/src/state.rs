//! Copyright (c) Scott A Dixon
//!
//! The versioned form of a kit's state in one run, which an application includes in its
//! versioned host state.
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};

/// A kit's state in one run, written with the version of its serialised form.
pub trait Versioned: Sized {
    /// The version of a run's serialised form: this state and the kit's tokens the run holds.
    const STATE_VERSION: u32;
    /// The state with its version, for the application's host state.
    fn to_versioned(&self) -> Result<Value, String>
    where
        Self: Serialize,
    {
        Ok(json!({
            "version": Self::STATE_VERSION,
            "state": serde_json::to_value(self).map_err(|error| error.to_string())?,
        }))
    }
    /// The state `to_versioned` wrote. Another version is refused.
    fn from_versioned(value: &Value) -> Result<Self, String>
    where
        Self: DeserializeOwned,
    {
        let version = value["version"].as_u64();
        if version != Some(u64::from(Self::STATE_VERSION)) {
            return Err(format!(
                "run state version {version:?} is not {}",
                Self::STATE_VERSION
            ));
        }
        serde_json::from_value(value["state"].clone()).map_err(|error| error.to_string())
    }
}
