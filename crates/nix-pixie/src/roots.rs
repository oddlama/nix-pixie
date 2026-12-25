//! Temporary Nix GC roots owned by one controller invocation.

use std::path::PathBuf;

use anyhow::Result;

use crate::state::{PrivateDir, private_dir};

/// Nix creates one indirect root per output under these two `--out-link`
/// prefixes. Keep them separate so that building the system doesn't release
/// the hooks, which may still be needed after the target boots.
pub struct BuildRoots(PrivateDir);

impl BuildRoots {
    pub fn new() -> Result<Self> {
        private_dir().map(Self)
    }

    pub fn hooks_link(&self) -> PathBuf {
        self.0.path().join("hooks")
    }

    pub fn system_link(&self) -> PathBuf {
        self.0.path().join("system")
    }
}
