//! The pinned alias, kept in a file so the CLI and a running loop share it.

use crate::config::{Config, data_dir};
use anyhow::Result;
use std::{fs, io::ErrorKind};

/// An empty string unpins, even when the config pins something.
pub fn set(alias: &str) -> Result<()> {
    let dir = data_dir()?;
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("pin"), alias)?;
    tracing::info!("pinned alias: {:?}", alias);
    Ok(())
}

pub fn current(config: &Config) -> Result<Option<String>> {
    let alias = match fs::read_to_string(data_dir()?.join("pin")) {
        Ok(alias) => alias.trim().to_owned(),
        Err(e) if e.kind() == ErrorKind::NotFound => config.pinned_alias.clone(),
        Err(e) => return Err(e.into()),
    };
    Ok((!alias.is_empty()).then_some(alias))
}
