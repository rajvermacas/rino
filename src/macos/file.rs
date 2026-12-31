//! Files that stay on the disk while they are used.

use anyhow::Result;
use std::{fs::File, path::Path};

/// A file that is never written to while Rino runs. macOS reads its parts when they are
/// needed and can drop them again. Stays open until Rino quits, so map each file once.
pub fn map(path: &Path) -> Result<&'static [u8]> {
    let file = File::open(path)?;
    // SAFETY: an update puts new files in place of the models and never changes them.
    let map = unsafe { memmap2::Mmap::map(&file)? };
    Ok(Box::leak(Box::new(map)))
}
