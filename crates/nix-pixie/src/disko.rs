//! The target's side of formatting: checking the disks the operator chose,
//! linking the ones disko addresses by role, and running the disko script
//! the controller built and pushed into the live store.
//!
//! The controller decides what to format; the agent re-checks right before
//! anything happens, because the inventory the operator saw may be stale (a
//! USB stick plugged in since) and because a buggy or confused controller
//! must still not wipe the installer's own boot medium.

use std::collections::BTreeSet;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result};
use nix_pixie_proto::ctrl::{DiskAssignment, KeyFile};
use nix_pixie_proto::inventory::Disk;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::child;
use crate::inventory;
use crate::net::{Stream, sanitise};
use crate::plan;
use crate::state::StateDir;
use crate::store::{self, is_store_path};

/// Where agnostic disko configs find their disks.
pub const BY_PIXIE: &str = "/dev/disk/by-pixie";
/// State file listing the disks formatted during this boot.
const FORMATTED: &str = "formatted";

/// Post-disko snapshots survive agent restarts. Disk sequence numbers are
/// only unique within a boot, even if a custom state directory outlives it.
#[derive(Serialize, Deserialize)]
struct Formatted {
    boot_id: String,
    disks: Vec<Disk>,
}

fn boot_id() -> Result<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .context("reading the Linux boot ID")?;
    anyhow::ensure!(!id.trim().is_empty(), "missing Linux boot ID");
    Ok(id.trim().to_owned())
}

/// Legacy name-only files, damaged files and other boots grant no trust.
pub fn formatted(state: &StateDir) -> Vec<Disk> {
    let Some(saved) = state
        .read(FORMATTED)
        .and_then(|text| serde_json::from_str::<Formatted>(&text).ok())
        .filter(|saved| boot_id().is_ok_and(|id| id == saved.boot_id))
    else {
        return Vec::new();
    };
    saved.disks
}

/// A role or kernel name we are willing to put into a path.
pub fn is_plain_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && name.len() <= 64
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A single formatting request. Keep the labels as well as the assignments:
/// another disk can introduce a clash while the controller is away.
pub struct DiskPlan {
    pub disks: Vec<DiskAssignment>,
    pub labels: BTreeSet<String>,
}

impl DiskPlan {
    /// Both checks use the inventory sent at pairing, never a new baseline
    /// taken at preparation. Only selected disks have to be unchanged.
    pub fn check<'a>(
        &self,
        original: &'a [Disk],
        present: &'a [Disk],
    ) -> Result<Vec<&'a Disk>, String> {
        check_assignments(&self.disks)?;
        let mut selected = Vec::new();
        for assignment in &self.disks {
            let (before, now) = same_device(&assignment.device, original, present)?;
            if let Some(reason) = plan::unusable(before).or_else(|| plan::unusable(now)) {
                return Err(reason);
            }
            if before != now {
                return Err(format!(
                    "{} changed since pairing; check its contents and mounts, then pair again",
                    assignment.device
                ));
            }
            selected.push(now);
        }
        let formatting = self.disks.iter().map(|d| d.device.as_str()).collect();
        plan::check_name_clashes(&self.labels, &formatting, original)?;
        plan::check_name_clashes(&self.labels, &formatting, present)?;
        Ok(selected)
    }

    async fn revalidate(&self, state: &StateDir, original: &[Disk]) -> Result<(), String> {
        let present = inventory::disks(&formatted(state))
            .await
            .map_err(|e| format!("can't list the disks: {e:#}"))?;
        let selected = self.check(original, &present)?;
        for disk in selected.iter().filter(|d| !d.has_data()) {
            check_empty(&disk.name).await?;
        }
        // Catch a name reused while lsblk or a later probe was still running.
        for disk in selected {
            let path = format!("/sys/class/block/{}/diskseq", disk.name);
            let seq = std::fs::read_to_string(&path).map_err(|e| format!("reading {path}: {e}"))?;
            if seq.trim().parse::<u64>() != Ok(disk.diskseq) {
                return Err(format!("{} changed during the disk check", disk.name));
            }
        }
        Ok(())
    }

    /// Check the plan before creating any role links.
    pub async fn prepare(&self, state: &StateDir, original: &[Disk]) -> Result<(), String> {
        self.revalidate(state, original).await?;
        for disk in self.disks.iter().filter(|d| d.link) {
            link(Path::new(BY_PIXIE), &disk.role, &disk.device)
                .map_err(|e| format!("linking {BY_PIXIE}/{}: {e:#}", disk.role))?;
        }
        Ok(())
    }

    /// Don't run a script through a role link that was replaced after preparation.
    pub fn check_links(&self, dir: &Path) -> Result<(), String> {
        for disk in self.disks.iter().filter(|d| d.link) {
            let path = dir.join(&disk.role);
            let expected = Path::new("../..").join(&disk.device);
            if !std::fs::read_link(&path).is_ok_and(|target| target == expected) {
                return Err(format!(
                    "{} no longer points to {}",
                    path.display(),
                    disk.device
                ));
            }
        }
        Ok(())
    }

    /// The copy and hooks after formatting may take a long time. Before
    /// installing the boot loader, check every approved disk's identity and
    /// aliases again, but not contents or mounts: disko has changed those.
    pub fn check_install(
        &self,
        original: &[Disk],
        present: &[Disk],
        links: &Path,
    ) -> Result<(), String> {
        for assignment in &self.disks {
            same_device(&assignment.device, original, present)?;
        }
        self.check_links(links)
    }

    /// Only after successful disko: the contents and mounts should now be
    /// different, but a replacement device must not inherit retry permission.
    pub fn record_success(
        &self,
        state: &StateDir,
        original: &[Disk],
        after: &[Disk],
    ) -> Result<()> {
        let mut disks = formatted(state);
        for assignment in &self.disks {
            let (_, disk) =
                same_device(&assignment.device, original, after).map_err(anyhow::Error::msg)?;
            disks.retain(|d| d.name != disk.name);
            disks.push(disk.clone());
        }
        let saved = Formatted {
            boot_id: boot_id()?,
            disks,
        };
        state.write(FORMATTED, &serde_json::to_string(&saved)?)
    }
}

/// lsblk can read stale udev properties. Before relying on an approval for
/// an empty disk, also probe the device directly in read-only listing mode.
async fn check_empty(name: &str) -> Result<(), String> {
    let output = tokio::process::Command::new("wipefs")
        .args(["--no-act", "--noheadings", "--output", "TYPE", "--"])
        .arg(Path::new("/dev").join(name))
        .output()
        .await
        .map_err(|e| format!("checking {name} for signatures with wipefs: {e}"))?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Err(format!(
            "wipefs could not confirm that {name} is empty ({}): {}",
            output.status,
            sanitise(&String::from_utf8_lossy(&output.stderr), 160)
        ));
    }
    if !output.stdout.is_empty() {
        return Err(format!(
            "{name} contains signatures missing from the inventory; inspect it and pair again"
        ));
    }
    Ok(())
}

/// Match the Linux disk incarnation, not just its reusable kernel name.
fn same_device<'a>(
    name: &str,
    original: &'a [Disk],
    present: &'a [Disk],
) -> Result<(&'a Disk, &'a Disk), String> {
    let before = unique_disk(original, name)?;
    let now = unique_disk(present, name)?;
    if before.diskseq != now.diskseq
        || before.by_id != now.by_id
        || before.serial != now.serial
        || before.size_bytes != now.size_bytes
    {
        return Err(format!(
            "{name} changed identity or size since pairing; inspect it and pair again"
        ));
    }
    Ok((before, now))
}

fn unique_disk<'a>(disks: &'a [Disk], name: &str) -> Result<&'a Disk, String> {
    let disk = disks
        .iter()
        .find(|d| d.name == name)
        .ok_or_else(|| format!("{name} is gone or wasn't in the original inventory"))?;
    if disk.diskseq == 0 {
        return Err(format!("{name} has no Linux disk sequence number"));
    }
    let matches = disks.iter().filter(|other| {
        other.name == name
            || other.diskseq == disk.diskseq
            || other.by_id.iter().any(|id| disk.by_id.contains(id))
    });
    if matches.count() != 1 {
        return Err(format!("{name} has an ambiguous disk identity"));
    }
    Ok(disk)
}

/// Names must be plain, and no role or disk may appear twice.
pub fn check_assignments(disks: &[DiskAssignment]) -> Result<(), String> {
    if disks.is_empty() {
        return Err("no disks to format".into());
    }
    let mut roles = BTreeSet::new();
    let mut devices = BTreeSet::new();
    for disk in disks {
        if !is_plain_name(&disk.role) || !is_plain_name(&disk.device) {
            return Err("invalid disk or role name".into());
        }
        if !roles.insert(&disk.role) {
            return Err(format!("role {} assigned twice", disk.role));
        }
        if !devices.insert(&disk.device) {
            return Err(format!("{} assigned to two roles", disk.device));
        }
    }
    Ok(())
}

/// Points `<dir>/<role>` at the disk, relative like udev's own links, and
/// replaces whatever was there atomically.
pub fn link(dir: &Path, role: &str, device: &str) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(role);
    let tmp = dir.join(format!(".{role}.nix-pixie-tmp"));
    let _ = std::fs::remove_file(&tmp);
    symlink(Path::new("../..").join(device), &tmp)
        .with_context(|| format!("creating {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Runs the disko `script` for the prepared `plan`, sending its output to the
/// controller as it comes. The outer `Result` is about the control stream;
/// the inner one is disko's outcome, as a reason for the operator. After a
/// success, the key files it read stay for later hooks, until the returned
/// [`KeyFiles`] are wiped.
pub async fn run(
    state: &StateDir,
    stream: &mut Stream,
    script: &str,
    plan: &DiskPlan,
    original: &[Disk],
    key_files: &[KeyFile],
) -> Result<Result<KeyFiles, String>> {
    if !is_store_path(script) {
        return Ok(Err("not a store path".into()));
    }
    let valid = tokio::process::Command::new("nix-store")
        .args(["--check-validity", script])
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success());
    if !valid {
        return Ok(Err(format!("{script} is not in the live store")));
    }
    let written = match write_key_files(key_files) {
        Ok(written) => KeyFiles { paths: written },
        Err(reason) => return Ok(Err(reason)),
    };
    // The control connection may have been away for minutes. Check again
    // after store validation and key setup, immediately before spawning.
    if let Err(reason) = plan
        .revalidate(state, original)
        .await
        .and_then(|()| plan.check_links(Path::new(BY_PIXIE)))
    {
        return Ok(Err(reason));
    }
    info!(%script, key_files = written.paths.len(), "running disko");
    if let Err(reason) = child::run("disko", tokio::process::Command::new(script), stream).await? {
        return Ok(Err(reason));
    }
    let saved = inventory::disks(&[])
        .await
        .and_then(|after| plan.record_success(state, original, &after));
    if let Err(e) = saved {
        return Ok(Err(format!(
            "disko ran but recording the formatted disks failed: {e:#}"
        )));
    }
    Ok(Ok(written))
}

/// The key files disko read, kept on the installer's RAM disks for the
/// hooks after `install` (to enroll another way to unlock, say), until
/// wiped: overwritten with zeros and removed, when the target finishes or
/// the session ends.
#[derive(Debug, Default)]
pub struct KeyFiles {
    paths: Vec<PathBuf>,
}

impl KeyFiles {
    /// Keeps these files, written already, until wiped.
    #[must_use]
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths }
    }

    /// Overwrites and removes them.
    pub fn wipe(&mut self) {
        for path in self.paths.drain(..) {
            if let Err(e) = wipe(&path) {
                warn!(path = %path.display(), "wiping a key file: {e:#}");
            }
        }
    }
}

impl Drop for KeyFiles {
    fn drop(&mut self) {
        self.wipe();
    }
}

fn wipe(path: &Path) -> Result<()> {
    let len = std::fs::metadata(path)?.len();
    // Written 0400; only root writes to that as it is.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
    std::io::Write::write_all(&mut file, &vec![0; usize::try_from(len).unwrap_or(0)])?;
    file.sync_all()?;
    drop(file);
    std::fs::remove_file(path)?;
    Ok(())
}

/// Directories key files may go into. The installer's `/tmp` and `/run`
/// are in RAM; `check_key_path` makes sure.
const KEY_DIRS: [&str; 2] = ["/tmp", "/run"];

/// Where a key file may be written: a plain path under `/tmp` or `/run`,
/// on a filesystem in RAM according to `mountinfo`, so the key never
/// touches a disk. `Err` is a reason for the operator.
pub fn check_key_path(path: &str, mountinfo: &str) -> Result<(), String> {
    let candidate = Path::new(path);
    let plain = candidate
        .components()
        .skip(1)
        .all(|c| matches!(c, Component::Normal(_)));
    let under = KEY_DIRS
        .iter()
        .any(|dir| candidate.starts_with(dir) && candidate != Path::new(dir));
    if !candidate.is_absolute() || !plain || !under {
        return Err(format!(
            "{path}: key files must be plain paths under {}",
            KEY_DIRS.join(" or ")
        ));
    }
    let fstype = store::mounts(mountinfo)
        .filter(|(point, _)| candidate.starts_with(point))
        .max_by_key(|(point, _)| point.components().count())
        .map(|(_, fstype)| fstype);
    match fstype.as_deref() {
        Some("tmpfs" | "ramfs") => Ok(()),
        Some(other) => Err(format!(
            "{path} would be on {other}, and keys must never touch a disk"
        )),
        None => Err(format!("{path}: can't tell which filesystem it is on")),
    }
}

/// Writes the key files (0400, in 0700 directories it creates) and returns
/// their paths. On failure, removes the ones already written.
fn write_key_files(files: &[KeyFile]) -> Result<Vec<PathBuf>, String> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| format!("reading /proc/self/mountinfo: {e}"))?;
    let mut written = Vec::new();
    for file in files {
        let result = check_key_path(&file.path, &mountinfo).and_then(|()| {
            write_key_file(Path::new(&file.path), &file.contents)
                .map_err(|e| format!("writing {}: {e:#}", file.path))
        });
        if let Err(reason) = result {
            for path in &written {
                let _ = std::fs::remove_file(path);
            }
            return Err(reason);
        }
        written.push(PathBuf::from(&file.path));
    }
    Ok(written)
}

fn write_key_file(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(path)?;
    std::io::Write::write_all(&mut file, contents)?;
    Ok(())
}
