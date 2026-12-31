//! ONNX Runtime, which runs the speech detector and the English model.

use anyhow::Result;
use ort::environment::Environment;
use std::sync::{Mutex, PoisonError};

/// The one environment that a process may have, for everything that runs a model.
pub fn environment() -> Result<Environment> {
    static SHARED: Mutex<Option<Environment>> = Mutex::new(None);
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(environment) = &*shared {
        return Ok(environment.clone());
    }
    let environment = ort::init().with_telemetry(false).build()?;
    Ok(shared.insert(environment).clone())
}
