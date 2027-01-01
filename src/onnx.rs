//! ONNX Runtime, which runs the speech detector and the English model.

use anyhow::{Result, anyhow};
use ort::{
    environment::Environment,
    session::builder::{AutoDevicePolicy, SessionBuilder},
};
use std::sync::{Mutex, PoisonError};

/// Sets up a model to run on the processor, unless it asks for something else. Left to
/// itself, the library hands parts of a model to CoreML, which fails on some of ours.
pub fn builder() -> Result<SessionBuilder> {
    SessionBuilder::new(&environment()?)?
        .with_auto_device(AutoDevicePolicy::PreferCPU)
        // This error carries the builder, which can't cross threads.
        .map_err(|e| anyhow!("{e}"))
}

/// The one environment that a process may have, for everything that runs a model.
fn environment() -> Result<Environment> {
    static SHARED: Mutex<Option<Environment>> = Mutex::new(None);
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(environment) = &*shared {
        return Ok(environment.clone());
    }
    let environment = ort::init().with_telemetry(false).build()?;
    Ok(shared.insert(environment).clone())
}
