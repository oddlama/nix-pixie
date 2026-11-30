//! Where what the install writes into the installed system ends up once it
//! boots.
//!
//! The install writes below the root disko mounted, onto the filesystems
//! disko made. The booted system mounts more than that: bind mounts (the way
//! impermanence and its kin show persistent directories in place) and
//! filesystems in memory. Whatever the install wrote below one of those is
//! hidden behind it, or gone. Such paths are refused rather than written:
//! the configuration (or the hook) names the path that is kept instead.
//!
//! Only mounts are seen. Persistence that links or mounts single files from a
//! service of its own (impermanence's `files`) isn't.

use std::path::Path;

use anyhow::{Result, bail};

use crate::system::Mount;

/// Filesystem types that keep nothing across boots, or don't store files at
/// all.
const NOT_STORED: [&str; 18] = [
    "tmpfs",
    "ramfs",
    "devtmpfs",
    "proc",
    "sysfs",
    "devpts",
    "securityfs",
    "efivarfs",
    "cgroup",
    "cgroup2",
    "mqueue",
    "hugetlbfs",
    "configfs",
    "debugfs",
    "tracefs",
    "bpf",
    "pstore",
    "binfmt_misc",
];

/// Where a path of the installed system ends up once it boots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement<'a> {
    /// On a filesystem that the install writes to and the booted system
    /// mounts again.
    Kept,
    /// Below a bind mount: the booted system shows another directory there,
    /// which hides what the install wrote. `instead` is the path that is
    /// shown, where it belongs (unknown if the mount names no source).
    Hidden {
        mount: &'a Mount,
        instead: Option<String>,
    },
    /// On a filesystem that keeps nothing across boots.
    Lost(&'a Mount),
}

/// Where `path` (absolute, in the installed system) ends up: decided by the
/// deepest mount above it. Of several mounts at one point, the one that
/// hides or loses it wins, since which of them comes last can't be told.
pub fn placement<'a>(mounts: &'a [Mount], path: &str) -> Placement<'a> {
    let path = Path::new(path);
    let deepest = mounts
        .iter()
        .filter(|mount| path.starts_with(&mount.mount_point))
        .map(|mount| (mount, classify(mount, path)))
        .max_by_key(|(mount, placement)| {
            let depth = Path::new(&mount.mount_point).components().count();
            let severity = match placement {
                Placement::Kept => 0,
                Placement::Lost(_) => 1,
                Placement::Hidden { .. } => 2,
            };
            (depth, severity)
        });
    deepest.map_or(Placement::Kept, |(_, placement)| placement)
}

/// What `mount` does to `path`, which is below it.
fn classify<'a>(mount: &'a Mount, path: &Path) -> Placement<'a> {
    if mount.is_bind() {
        let instead = mount.source.as_ref().and_then(|source| {
            let rest = path.strip_prefix(&mount.mount_point).ok()?;
            Some(if rest.as_os_str().is_empty() {
                source.clone()
            } else {
                Path::new(source).join(rest).to_string_lossy().into_owned()
            })
        });
        return Placement::Hidden { mount, instead };
    }
    if NOT_STORED.contains(&mount.fs_type.as_str()) {
        return Placement::Lost(mount);
    }
    Placement::Kept
}

impl Placement<'_> {
    /// Why the booted system wouldn't find `what` (e.g. "the host key") at
    /// `path`, or `None` if it would.
    pub fn problem(&self, what: &str, path: &str, configuration: &str) -> Option<String> {
        let who = format!("nixosConfigurations.{configuration}");
        match self {
            Self::Kept => None,
            Self::Hidden { mount, .. } => Some(format!(
                "{what} would go to {path}, but {who} bind-mounts {} over {}: once it boots, \
                 that is shown there instead of what the install wrote",
                mount.source.as_deref().unwrap_or("another directory"),
                mount.mount_point
            )),
            Self::Lost(mount) => Some(format!(
                "{what} would go to {path}, but {who} mounts a {} at {}: nothing written \
                 there is kept across boots",
                mount.fs_type, mount.mount_point
            )),
        }
    }

    /// The path the booted system shows at the refused one, if it is hidden
    /// by a bind mount that names its source.
    pub fn instead(&self) -> Option<&str> {
        match self {
            Self::Hidden { instead, .. } => instead.as_deref(),
            Self::Kept | Self::Lost(_) => None,
        }
    }
}

/// Refuses a host key path the booted system wouldn't find the key at.
pub fn check_host_key(mounts: &[Mount], path: &str, configuration: &str) -> Result<()> {
    let placement = placement(mounts, path);
    let Some(problem) = placement.problem("the host key", path, configuration) else {
        return Ok(());
    };
    match placement.instead() {
        Some(instead) => bail!(
            "{problem}. Have services.openssh.hostKeys name the key at {instead} instead, \
             where it is kept"
        ),
        None => bail!(
            "{problem}. Have services.openssh.hostKeys name the key on a filesystem that is \
             kept across boots"
        ),
    }
}

/// Refuses hooks' files (`$PIXIE_OUT/files/<path>`, and directories from
/// `files.json`) that the booted system wouldn't find.
pub fn check_files<'p>(
    mounts: &[Mount],
    paths: impl IntoIterator<Item = &'p str>,
    configuration: &str,
) -> Result<()> {
    for path in paths {
        let placement = placement(mounts, path);
        let Some(problem) = placement.problem("a hook's file", path, configuration) else {
            continue;
        };
        match placement.instead() {
            Some(instead) => {
                bail!("{problem}. Have the hook write $PIXIE_OUT/files{instead} instead")
            }
            None => {
                bail!("{problem}. Have the hook write it to a filesystem that is kept across boots")
            }
        }
    }
    Ok(())
}
