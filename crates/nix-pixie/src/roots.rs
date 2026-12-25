//! Temporary Nix GC roots owned by one controller invocation.

use std::path::{Path, PathBuf};

use anyhow::Result;
use tracing::warn;

/// Nix creates one indirect root per output under these two `--out-link`
/// prefixes. Keep them separate so that building the system doesn't release
/// the hooks, which may still be needed after the target boots.
pub struct BuildRoots {
    dir: PathBuf,
    hooks: PathBuf,
    system: PathBuf,
}

impl BuildRoots {
    pub fn new() -> Result<Self> {
        let dir = crate::state::private_dir()?;
        Ok(Self {
            hooks: dir.join("hooks"),
            system: dir.join("system"),
            dir,
        })
    }

    /// Prefix for a single build of all the hook packages.
    pub fn link(&self) -> &Path {
        &self.hooks
    }

    /// Prefix for disko, the system closure and any staging script.
    pub fn system_link(&self) -> &Path {
        &self.system
    }
}

impl Drop for BuildRoots {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            warn!(dir = %self.dir.display(), "removing the installation's GC roots: {e}");
        }
    }
}
