//! The user's flake as the controller sees it: the `pixie` output (see
//! `nix/lib.nix`), and where to write files back into the repository.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use nix_pixie_proto::inventory::{Firmware, Inventory};
use rustix::fs::{self, AtFlags, Mode, OFlags, ResolveFlags};
use rustix::io::Errno;
use serde::Deserialize;
use tracing::{debug, info};

/// Must match `metadataVersion` in `nix/lib.nix`.
const METADATA_VERSION: u32 = 1;

/// The flake's `pixie` output (`nix/lib.nix`'s `mkMetadata`).
#[derive(Debug, Clone, Deserialize)]
pub struct Metadata {
    pub version: u32,
    pub machines: BTreeMap<String, Machine>,
}

/// One machine of the flake: which configuration it installs, and how to
/// recognise it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Machine {
    pub configuration: String,
    #[serde(rename = "match")]
    pub hints: Hints,
    pub disks: Disks,
    pub host_key: HostKey,
    pub facter: Facter,
    #[serde(default)]
    pub firmware: FirmwareAssumed,
    #[serde(default)]
    pub secrets: Secrets,
    #[serde(default)]
    pub boot_check: BootCheck,
    #[serde(default)]
    pub secure_boot: SecureBoot,
    /// Enabled hooks, by name (see `crate::hooks`).
    pub hooks: BTreeMap<String, Hook>,
}

/// A program the controller runs at some point of the install.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Hook {
    /// An app or package of the flake, or an installable with `#`.
    pub command: String,
    pub args: Vec<String>,
    /// Steps or hooks that must be done first.
    pub after: Vec<String>,
    /// Steps or hooks that must wait for it.
    pub before: Vec<String>,
}

/// Identifiers that suggest a target is this machine. Not authentication:
/// the operator approves every target.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hints {
    pub mac: Vec<String>,
    pub dmi_serial: Vec<String>,
    /// Serial numbers from DMI or the device tree.
    #[serde(default)]
    pub serial: Vec<String>,
}

/// Where the installed system's SSH host key comes from.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostKey {
    pub mode: HostKeyMode,
    /// Pull mode: where to record the public key, relative to the flake.
    pub public_key_path: Option<String>,
}

/// See `hostKey.mode` in `nix/options.nix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostKeyMode {
    /// The installed system makes its own on first boot.
    None,
    /// The controller provides it from a hook.
    Push,
    /// The target generates it during the install.
    Pull,
}

/// How the machine's disks are chosen.
#[derive(Debug, Clone, Deserialize)]
pub struct Disks {
    /// Pinned mode: where the chosen disks are recorded, relative to the
    /// flake. `None`: whatever the disko config names.
    pub file: Option<String>,
    /// Which disk a role takes when nobody says, by role.
    #[serde(default)]
    pub rules: BTreeMap<String, crate::plan::DiskRule>,
}

/// The placeholder in per-device paths for the install's id.
pub const ID: &str = "{id}";

/// Checks an install's id (`--id`, or a hook's `$PIXIE_OUT/id`): it goes
/// into paths in the repository.
///
/// # Errors
///
/// If it is anything but 1 to 64 letters, digits, `.`, `_` and `-`, or
/// starts with a `.`.
pub fn check_id(id: &str) -> Result<()> {
    let plain = (1..=64).contains(&id.len())
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !plain {
        bail!(
            "{id:?} is not an id: 1 to 64 letters, digits, `.`, `_` and `-`, not starting with `.`"
        );
    }
    Ok(())
}

/// `path` (the machine's `option`) with `{id}` replaced by the install's
/// id.
///
/// # Errors
///
/// If the path uses `{id}` and there is no id.
pub fn with_id(path: &str, id: Option<&str>, option: &str) -> Result<String> {
    if !path.contains(ID) {
        return Ok(path.to_string());
    }
    let id = id.with_context(|| {
        format!(
            "{option} ({path}) uses {ID}, but this install has no id: pass --id, or have a hook \
             write it to $PIXIE_OUT/id before it is needed"
        )
    })?;
    Ok(path.replace(ID, id))
}

/// How the controller checks that the installed system came up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum BootCheck {
    /// Ask its SSH server for the host key (if it runs one).
    #[default]
    Ssh,
    /// The hooks after `boot` are the check: they wait for the machine
    /// their own way, e.g. on a serial port, and may report the host key
    /// they saw.
    Hooks,
    /// Don't check.
    #[serde(rename = "none")]
    #[value(name = "none")]
    Nothing,
}

/// The machine's Secure Boot, where its configuration enrolls lanzaboote's
/// keys by itself (`boot.lanzaboote.autoEnrollKeys`).
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureBoot {
    #[serde(default)]
    pub prepare_keys: PrepareKeys,
}

/// When lanzaboote's units make the keys and stage them on the ESP, for
/// systemd-boot to enroll (`secureBoot.prepareKeys`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrepareKeys {
    /// During the install, in the installed system: systemd-boot enrolls
    /// them on the first boot, before Linux starts.
    #[default]
    Install,
    /// On the installed system's first boot, as lanzaboote alone does,
    /// which then reboots (or not) for systemd-boot to enroll them.
    FirstBoot,
}

/// Where secrets hooks give the controller for the repository go.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Secrets {
    /// Age recipients or SSH public keys they are encrypted to.
    #[serde(default)]
    pub recipients: Vec<String>,
}

/// What to assume about the machine's firmware, where the installer can't
/// tell; `None`: as the installer sees it.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareAssumed {
    pub uefi: Option<bool>,
    pub setup_mode: Option<bool>,
}

impl FirmwareAssumed {
    /// The firmware the installer saw, with what is assumed instead.
    pub fn apply(self, seen: &Firmware) -> Firmware {
        Firmware {
            uefi: self.uefi.unwrap_or(seen.uefi),
            secure_boot: seen.secure_boot,
            setup_mode: self.setup_mode.or(seen.setup_mode),
        }
    }
}

/// Where the machine's nixos-facter report goes, if it wants one.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Facter {
    pub report_path: Option<String>,
    #[serde(default)]
    pub mode: crate::facter::Mode,
    /// Fields to leave out when comparing, besides [`crate::facter::VOLATILE`].
    #[serde(default)]
    pub ignore: Vec<String>,
}

/// A machine whose hints match a target, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub machine: String,
    pub reasons: Vec<String>,
}

/// Evaluates `<flake>#pixie` with the user's `nix`.
pub async fn load(flake: &str) -> Result<Metadata> {
    let started = std::time::Instant::now();
    let attr = format!("{flake}#pixie");
    let output = crate::nix::command()
        .args(["eval", "--json", &attr])
        .output()
        .await
        .context("running `nix eval` (is Nix installed?)")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("does not provide attribute") {
            bail!(
                "{flake} has no `pixie` output; add nix-pixie's flakeModules.default or lib.mkPixie"
            );
        }
        bail!("`nix eval {attr}` failed:\n{}", stderr.trim());
    }
    let metadata = parse(&output.stdout)?;
    info!(
        %flake,
        machines = metadata.machines.len(),
        seconds = started.elapsed().as_secs_f64(),
        "loaded the machines"
    );
    Ok(metadata)
}

pub fn parse(json: &[u8]) -> Result<Metadata> {
    let metadata: Metadata =
        serde_json::from_slice(json).context("unexpected format of the `pixie` output")?;
    if metadata.version != METADATA_VERSION {
        bail!(
            "the flake's `pixie` output has version {}, this nix-pixie understands {METADATA_VERSION}; \
             use matching versions of the nix-pixie flake and binary",
            metadata.version
        );
    }
    Ok(metadata)
}

impl Metadata {
    /// Machines whose hints match the target. Hints identify, they don't
    /// authenticate: the operator still approves.
    pub fn suggest(&self, inventory: &Inventory) -> Vec<Suggestion> {
        self.machines
            .iter()
            .filter_map(|(name, machine)| {
                let mut reasons: Vec<String> = inventory
                    .nics
                    .iter()
                    .filter(|nic| {
                        machine
                            .hints
                            .mac
                            .iter()
                            .any(|mac| mac.eq_ignore_ascii_case(&nic.mac))
                    })
                    .map(|nic| format!("MAC {} ({})", nic.mac, nic.name))
                    .collect();
                if let Some(serial) = &inventory.dmi.serial
                    && (machine.hints.dmi_serial.contains(serial)
                        || machine.hints.serial.contains(serial))
                {
                    reasons.push(format!("DMI serial {serial}"));
                }
                if let Some(serial) = &inventory.device_tree.serial
                    && machine.hints.serial.contains(serial)
                {
                    reasons.push(format!("device-tree serial {serial}"));
                }
                (!reasons.is_empty()).then(|| Suggestion {
                    machine: name.clone(),
                    reasons,
                })
            })
            .collect()
    }
}

/// The directory of a flake reference that points at a local checkout, if
/// it does. Files can only be written back into those.
pub fn local_flake_dir(flake: &str) -> Option<PathBuf> {
    let path = flake
        .strip_prefix("path:")
        .or_else(|| flake.strip_prefix("git+file://"))
        .map_or(flake, |rest| rest.split(['?', '#']).next().unwrap_or(rest));
    // Anything else with a scheme (github:, git+https:, ...) is remote.
    if path.contains(':') {
        return None;
    }
    let dir = std::fs::canonicalize(path).ok()?;
    regular_at(fs::CWD, &dir.join("flake.nix")).ok()??;
    Some(dir)
}

fn check_relative(relative: &Path) -> Result<()> {
    let plain = relative.to_str().is_some_and(|s| {
        !s.contains('\0') && s.split('/').all(|c| !matches!(c, "" | "." | ".." | ".git"))
    });
    ensure!(
        plain,
        "`{}` is not a plain path inside the repository",
        relative.display()
    );
    Ok(())
}

/// Pin a regular file without opening a device or blocking on a FIFO. Only
/// absence (including a missing parent) is optional, never a dangling link.
fn regular_at(dir: impl AsFd, path: &Path) -> Result<Option<File>> {
    let fd = match fs::openat2(
        dir,
        path,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    ) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => bail!("refusing a symlink in {}", path.display()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        fd.metadata()?.is_file(),
        "{} is not a regular file",
        path.display()
    );
    Ok(Some(fd))
}

fn proc_fd(fd: &impl AsRawFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

fn lookup(root: &Path, relative: &str) -> Result<(PathBuf, Option<File>)> {
    check_relative(Path::new(relative))?;
    let path = root.join(relative);
    let file = regular_at(fs::CWD, &path).with_context(|| format!("reading {}", path.display()))?;
    Ok((path, file))
}

/// Check the configured name, including any existing components. This is
/// not authority to open the path later: publication resolves it afresh.
pub fn repo_path(root: &Path, relative: &str) -> Result<PathBuf> {
    Ok(lookup(root, relative)?.0)
}

/// Reopen the checked inode for reading, not the (possibly changed) path.
pub(crate) fn open_in_repo(root: &Path, relative: &str) -> Result<(PathBuf, Option<File>)> {
    let (path, file) = lookup(root, relative)?;
    let opened = file
        .map(|fd| File::open(proc_fd(&fd)))
        .transpose()
        .with_context(|| format!("opening {}", path.display()))?;
    Ok((path, opened))
}

/// Which existing file, if any, the publisher may replace.
#[derive(Clone, Copy)]
enum Publication<'a> {
    Create,
    Replace,
    Locked(&'a File),
}

/// Writes `contents` to `path` (creating directories) and `git add`s it, since
/// flakes ignore untracked files. Never commits.
pub async fn write_into_repo(root: &Path, path: &Path, contents: &[u8]) -> Result<()> {
    publish(root, path, contents, Publication::Replace).await?;
    Ok(())
}

/// Only replace the inode whose contents the caller checked under lock.
pub(crate) async fn update_locked(
    root: &Path,
    path: &Path,
    contents: &[u8],
    lock: &File,
) -> Result<()> {
    publish(root, path, contents, Publication::Locked(lock)).await?;
    Ok(())
}

/// Publish a shared baseline once. If another install won the race, the
/// caller must compare against its file rather than replacing it.
pub async fn create_in_repo(root: &Path, path: &Path, contents: &[u8]) -> Result<bool> {
    publish(root, path, contents, Publication::Create).await
}

async fn publish(root: &Path, path: &Path, contents: &[u8], how: Publication<'_>) -> Result<bool> {
    let relative = path
        .strip_prefix(root)
        .with_context(|| format!("{} is outside {}", path.display(), root.display()))?;
    check_relative(relative)?;
    let root = fs::openat2(
        fs::CWD,
        root,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .with_context(|| format!("opening checkout {}", root.display()))?;
    let published = publish_at(&root, relative, contents, how)
        .with_context(|| format!("writing {}", path.display()))?;
    if published {
        stage(&root, relative).await?;
    }
    // A competing creator only counts as a winner if it left a regular file.
    regular_at(&root, relative)?
        .with_context(|| format!("{} disappeared during publication", path.display()))?;
    Ok(published)
}

/// Walk one component at a time. Even a competing mkdir must pass the
/// same no-follow open before we can use it for the next component.
fn parent_dir(root: &OwnedFd, parent: &Path, create: bool) -> Result<OwnedFd> {
    let mut dir = root.try_clone()?;
    for component in parent {
        let open = || {
            fs::openat(
                &dir,
                component,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
        };
        dir = match open() {
            Err(Errno::NOENT) if create => {
                match fs::mkdirat(&dir, component, Mode::from_raw_mode(0o777)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                open()?
            }
            result => result?,
        };
    }
    Ok(dir)
}

/// The temporary file, atomic link/rename and cleanup all use the same
/// directory descriptor, never re-traversing a possibly swapped parent.
fn publish_at(root: &OwnedFd, path: &Path, contents: &[u8], how: Publication<'_>) -> Result<bool> {
    let parent = path.parent().context("missing repository parent")?;
    let name = Path::new(path.file_name().context("missing repository file name")?);
    let dir = parent_dir(root, parent, !matches!(how, Publication::Locked(_)))?;
    let tmp = format!(".nix-pixie-{:016x}.tmp", rand::random::<u64>());
    let mut file = File::from(fs::openat(
        &dir,
        &tmp,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::from_raw_mode(0o666),
    )?);
    let result = (|| {
        file.write_all(contents)?;
        // Check from the root as well: the parent may have moved during the write.
        check_same(root, &parent.join(&tmp), &file)?;
        if matches!(how, Publication::Create) {
            return match fs::linkat(&dir, &tmp, &dir, name, AtFlags::empty()) {
                Ok(()) => Ok(true),
                Err(Errno::EXIST) => Ok(false),
                Err(e) => Err(e.into()),
            };
        }
        if let Publication::Locked(lock) = how {
            check_same(&dir, name, lock)?;
        } else {
            regular_at(&dir, name)?;
        }
        fs::renameat(&dir, &tmp, &dir, name)?;
        Ok(true)
    })();
    if result.is_err() || matches!(how, Publication::Create) {
        let _ = fs::unlinkat(&dir, &tmp, AtFlags::empty());
    }
    result
}

fn check_same(dir: &OwnedFd, path: &Path, file: &File) -> Result<()> {
    let current =
        regular_at(dir, path)?.with_context(|| format!("{} disappeared", path.display()))?;
    let held = fs::fstat(file)?;
    let now = fs::fstat(current)?;
    ensure!(
        held.st_dev == now.st_dev && held.st_ino == now.st_ino,
        "{} was replaced; review it and start over",
        path.display()
    );
    Ok(())
}

async fn stage(root: &OwnedFd, path: &Path) -> Result<()> {
    let in_git = tokio::process::Command::new("git")
        .current_dir(proc_fd(root))
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .await
        .is_ok_and(|o| o.status.success());
    if in_git {
        git_add(root, path).await?;
        debug!(path = %path.display(), "git add");
    }
    Ok(())
}

/// `git add path`, waiting for another `git` (another install running side
/// by side) that holds the index's lock, for up to 30 s.
async fn git_add(root: &OwnedFd, path: &Path) -> Result<()> {
    let mut pause = std::time::Duration::from_millis(50);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        // Git takes a path, not an fd. Check it again after every wait.
        regular_at(root, path)?
            .with_context(|| format!("{} disappeared before git add", path.display()))?;
        let added = tokio::process::Command::new("git")
            .current_dir(proc_fd(root))
            .args(["--literal-pathspecs", "add", "--"])
            .arg(path)
            .output()
            .await
            .context("running `git add`")?;
        if added.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&added.stderr);
        if stderr.contains("index.lock") && tokio::time::Instant::now() + pause < deadline {
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(std::time::Duration::from_secs(2));
            continue;
        }
        bail!("`git add {}` failed: {}", path.display(), stderr.trim());
    }
}
