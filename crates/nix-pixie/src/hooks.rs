//! Hooks: programs from the user's flake that the controller runs at points
//! of the install, ordered by `after` and `before` against the install's own
//! steps and against each other.
//!
//! The steps are nodes of the same graph, chained in their fixed order, so
//! `after = [ "host-key" ]; before = [ "build" ]` places a hook between the
//! two. Every hook comes after `approve`. Among everything that may run
//! next, hooks go first (by name), so each runs as early as its constraints
//! allow.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context as _, Result, bail};
use nix_pixie_proto::ctrl::{Account, PlacedFile};
use serde::{Deserialize, Serialize};
use tokio::net::UnixListener;
use tracing::info;
use zeroize::Zeroizing;

use crate::metadata::{self, Hook};
use crate::state::private_ram_dir;
use crate::target::{self, Target};
use crate::ui;
use crate::{nix, nixlog};

mod process;

/// The install's own steps, in the order they happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    /// The operator approved the target; its inventory is known.
    Approve,
    /// The facter report is in the repository (if the machine wants one).
    Facter,
    /// The pulled host key is recorded (in pull mode).
    HostKey,
    /// The disks are chosen, and recorded in pinned mode.
    Disks,
    /// The disko script and the system are built.
    Build,
    /// disko formatted the disks; the installed system's root is mounted.
    Format,
    /// The system is in the target's store.
    Copy,
    /// `nixos-install` set the profile and installed the boot loader.
    Install,
    /// lanzaboote's Secure Boot keys are made and staged on the ESP (if
    /// the configuration enrolls them and the machine has them prepared
    /// during the install).
    SecureBoot,
    /// Unmounted and exported; the target reboots or powers off.
    Finish,
    /// The installed system answered over SSH, with the expected key.
    Boot,
}

impl Step {
    pub const ALL: [Self; 11] = [
        Self::Approve,
        Self::Facter,
        Self::HostKey,
        Self::Disks,
        Self::Build,
        Self::Format,
        Self::Copy,
        Self::Install,
        Self::SecureBoot,
        Self::Finish,
        Self::Boot,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Facter => "facter",
            Self::HostKey => "host-key",
            Self::Disks => "disks",
            Self::Build => "build",
            Self::Format => "format",
            Self::Copy => "copy",
            Self::Install => "install",
            Self::SecureBoot => "secure-boot",
            Self::Finish => "finish",
            Self::Boot => "boot",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Which hooks run right after each step, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Schedule {
    after: BTreeMap<Step, Vec<String>>,
}

impl Schedule {
    /// The hooks to run once `step` is done.
    pub fn after(&self, step: Step) -> &[String] {
        self.after.get(&step).map_or(&[], Vec::as_slice)
    }

    /// Every hook with the step it follows, in running order.
    pub fn all(&self) -> impl Iterator<Item = (Step, &str)> {
        self.after
            .iter()
            .flat_map(|(step, hooks)| hooks.iter().map(move |h| (*step, h.as_str())))
    }
}

/// A node of the ordering graph.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    // Hooks sort before steps: they go first when both may run.
    Hook(String),
    Step(Step),
}

/// Orders `hooks` against the steps and each other. Refuses unknown names,
/// hooks named like steps, hooks before `approve`, and cycles.
pub fn schedule(hooks: &BTreeMap<String, Hook>) -> Result<Schedule> {
    let resolve = |hook: &str, name: &str| -> Result<Node> {
        if let Some(step) = Step::from_name(name) {
            return Ok(Node::Step(step));
        }
        if hooks.contains_key(name) {
            return Ok(Node::Hook(name.to_string()));
        }
        let steps: Vec<&str> = Step::ALL.iter().map(|s| s.name()).collect();
        bail!(
            "hook {hook}: `{name}` is neither a step ({}) nor a hook",
            steps.join(", ")
        )
    };

    let mut edges: BTreeMap<Node, BTreeSet<Node>> = BTreeMap::new();
    let mut edge = |from: Node, to: Node| {
        edges.entry(from).or_default().insert(to);
    };
    for pair in Step::ALL.windows(2) {
        if let [a, b] = pair {
            edge(Node::Step(*a), Node::Step(*b));
        }
    }
    for (name, hook) in hooks {
        if Step::from_name(name).is_some() {
            bail!("hook {name} is named like a step of the install; rename it");
        }
        let me = Node::Hook(name.clone());
        edge(Node::Step(Step::Approve), me.clone());
        for after in &hook.after {
            edge(resolve(name, after)?, me.clone());
        }
        for before in &hook.before {
            let target = resolve(name, before)?;
            if target == Node::Step(Step::Approve) {
                bail!("hook {name} can't run before `approve`: hooks need an approved target");
            }
            edge(me.clone(), target);
        }
    }

    // Kahn's algorithm; the smallest ready node goes next (hooks first).
    let nodes: BTreeSet<Node> = Step::ALL
        .iter()
        .map(|s| Node::Step(*s))
        .chain(hooks.keys().map(|h| Node::Hook(h.clone())))
        .collect();
    let mut incoming: BTreeMap<&Node, usize> = nodes.iter().map(|n| (n, 0)).collect();
    for targets in edges.values() {
        for target in targets {
            if let Some(count) = incoming.get_mut(target) {
                *count += 1;
            }
        }
    }
    let mut ready: BTreeSet<&Node> = incoming
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(node, _)| *node)
        .collect();
    let mut schedule = Schedule::default();
    let mut last_step = None;
    let mut done = 0;
    while let Some(node) = ready.pop_first() {
        done += 1;
        match node {
            Node::Step(step) => last_step = Some(*step),
            Node::Hook(hook) => {
                // Every hook follows `approve`, so a step was done before it.
                let step = last_step.unwrap_or(Step::Approve);
                schedule.after.entry(step).or_default().push(hook.clone());
            }
        }
        for target in edges.get(node).into_iter().flatten() {
            if let Some(count) = incoming.get_mut(target) {
                *count -= 1;
                if *count == 0 {
                    ready.insert(target);
                }
            }
        }
    }
    if done < nodes.len() {
        let stuck: Vec<String> = incoming
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(node, _)| match node {
                Node::Hook(h) => format!("hook {h}"),
                Node::Step(s) => format!("step {s}"),
            })
            .collect();
        bail!(
            "the hooks' `after` and `before` form a cycle, involving {}",
            stuck.join(", ")
        );
    }
    Ok(schedule)
}

/// Most a hook may put into the installed system, in total. Larger things
/// belong in the configuration.
const MAX_FILES_BYTES: usize = 15 * 1024 * 1024;

/// The installable for a hook's command: a name in `flake`, or an
/// installable of its own if it has a `#`.
pub fn installable(flake: &str, command: &str) -> String {
    if command.contains('#') {
        command.to_string()
    } else {
        format!("{flake}#{command}")
    }
}

/// Hooks sharing an installable need only one evaluation, even if they
/// run with different arguments or at different steps.
pub fn by_installable(
    flake: &str,
    hooks: &BTreeMap<String, Hook>,
) -> BTreeMap<String, Vec<String>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (name, hook) in hooks {
        groups
            .entry(installable(flake, &hook.command))
            .or_default()
            .push(name.clone());
    }
    groups
}

/// How a package's program is found, like `nix run` and `lib.getExe` do.
const PROGRAM: &str = "p: {
  drv = p.drvPath;
  out = p.outPath;
  program = p.meta.mainProgram or (builtins.parseDrvName p.name).name;
}";

/// The derivation to build and where to find its main program afterwards.
#[derive(Deserialize)]
struct Package {
    drv: String,
    out: PathBuf,
    program: String,
}

async fn evaluate(installable: String, names: Vec<String>) -> Result<(Vec<String>, Package)> {
    let output = nix::command()
        .args(["eval", "--json", &installable, "--apply", PROGRAM])
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("running `nix eval` for {installable}"))?;
    if !output.status.success() {
        bail!(
            "hook {}: {installable} must be a package with a main program:\n{}",
            names.join(", hook "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let package = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "hook {}: unexpected evaluation result",
            names.join(", hook ")
        )
    })?;
    Ok((names, package))
}

/// Resolves each hook to its program and builds them, so a broken hook
/// fails before anything happens. Done once: running a hook later costs no
/// evaluation, and a hook that changes the repository can't change what
/// the others run. Keep `roots` alive through the last hook.
pub async fn resolve(
    flake: &str,
    hooks: &BTreeMap<String, Hook>,
    roots: &crate::roots::BuildRoots,
) -> Result<BTreeMap<String, PathBuf>> {
    // `nix eval` takes one installable. Leave attribute lookup (including
    // system-specific prefixes) to Nix, with at most two evaluators at once.
    let mut pending = by_installable(flake, hooks);
    let mut tasks = tokio::task::JoinSet::new();
    let mut builds = BTreeSet::new();
    let mut programs = BTreeMap::new();
    loop {
        while tasks.len() < 2
            && let Some((installable, names)) = pending.pop_first()
        {
            tasks.spawn(evaluate(installable, names));
        }
        let Some(result) = tasks.join_next().await else {
            break;
        };
        let (names, package) = result.context("joining a hook evaluation")??;
        builds.insert(format!("{}^out", package.drv));
        let program = package.out.join("bin").join(package.program);
        for name in names {
            programs.insert(name, program.clone());
        }
    }
    if builds.is_empty() {
        return Ok(programs);
    }
    let mut command = nix::command();
    command
        .args(["build", "--out-link"])
        .arg(roots.hooks_link())
        .args(builds)
        .kill_on_drop(true);
    let built = nixlog::run(command)
        .await
        .context("running `nix build` for the hooks")?;
    if !built.status.success() {
        bail!("building the hooks failed (see above)");
    }
    for (name, program) in &programs {
        if !program.is_file() {
            bail!("hook {name}: {} doesn't exist", program.display());
        }
    }
    Ok(programs)
}

/// The key of a hook's entry in the list of steps.
pub fn step_key(hook: &str) -> String {
    format!("hook:{hook}")
}

/// What a hook learns about the install so far, in `$PIXIE_CONTEXT`.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    pub machine: String,
    pub configuration: String,
    pub flake: String,
    /// `{ id, label, inventory }`.
    pub target: serde_json::Value,
    /// The pulled public host key (pull mode, from `host-key` on).
    pub host_key: Option<String>,
    /// The disk plan (from `disks` on).
    pub disks: Option<serde_json::Value>,
    /// The system's store path (from `build` on).
    pub system: Option<String>,
    /// Where the installed system is mounted on the target (`format` to
    /// `install`).
    pub root: Option<String>,
    /// Where disko's keys are on the target, in RAM (`format` to `finish`):
    /// for `target exec` (not `--chroot`, which has the installed system's
    /// `/tmp` and `/run`), e.g. to enroll another way to unlock.
    pub disk_keys: Option<Vec<String>>,
    /// What earlier hooks wrote into `$PIXIE_OUT/context.json`, by hook.
    pub outputs: BTreeMap<String, serde_json::Value>,
    /// The install's id (`--id`, or a hook's `$PIXIE_OUT/id`): which of
    /// many devices of one configuration this is.
    pub id: Option<String>,
    /// With `facter.mode = "compare"`: where the target's hardware differs
    /// from the report in the repository (JSON pointers).
    pub facter_differences: Option<Vec<String>>,
    /// For hooks after `boot` that check it (`bootCheck = "hooks"`): the
    /// host key the install put there, and how long they may take.
    pub expected_host_key: Option<String>,
    pub boot_timeout_secs: Option<u64>,
}

/// Runs a machine's hooks as the install passes its steps.
pub struct Runner {
    hooks: BTreeMap<String, Hook>,
    /// Each hook's program, from [`resolve`].
    programs: BTreeMap<String, PathBuf>,
    schedule: Schedule,
    /// Where hooks run: the repository.
    dir: PathBuf,
    pub context: Context,
    /// Files waiting for the installed system's root to be mounted.
    pending: Vec<PlacedFile>,
    /// Keys for disko, by path on the target, until the disks are formatted.
    disk_keys: BTreeMap<String, Zeroizing<Vec<u8>>>,
    /// Push mode: the host's private key, until the `host-key` step.
    host_key: Option<Zeroizing<Vec<u8>>>,
    /// Hooks whose program started at least once, even if it failed.
    ran: BTreeSet<String>,
    /// For `$PIXIE_OUT/encrypted/`.
    recipients: Vec<String>,
    /// From a hook after `boot`.
    seen_host_key: Option<String>,
}

impl Runner {
    pub fn new(
        hooks: BTreeMap<String, Hook>,
        programs: BTreeMap<String, PathBuf>,
        dir: PathBuf,
        context: Context,
    ) -> Result<Self> {
        Ok(Self {
            schedule: schedule(&hooks)?,
            hooks,
            programs,
            dir,
            context,
            pending: Vec::new(),
            disk_keys: BTreeMap::new(),
            host_key: None,
            ran: BTreeSet::new(),
            recipients: Vec::new(),
            seen_host_key: None,
        })
    }

    /// The host key a hook after `boot` saw, if one did.
    pub fn take_seen_host_key(&mut self) -> Option<String> {
        self.seen_host_key.take()
    }

    /// Encrypt what hooks put into `$PIXIE_OUT/encrypted/` to these age
    /// recipients or SSH keys (the machine's `secrets.recipients`).
    pub fn encrypt_to(&mut self, recipients: Vec<String>) {
        self.recipients = recipients;
    }

    /// The hooks that follow `step`, in the order they would run.
    pub fn scheduled_after(&self, step: Step) -> &[String] {
        self.schedule.after(step)
    }

    /// Runs the hooks that follow `step`. Files they write wait in
    /// [`Self::take_files`]. With a `target`, their programs can run there
    /// (`"$PIXIE" target exec`).
    pub async fn after(&mut self, step: Step, target: Option<Target<'_>>) -> Result<()> {
        for name in self.schedule.after(step).to_vec() {
            // A wrong PIN or a timeout shouldn't cost the install: each try
            // starts from scratch, with an empty $PIXIE_OUT.
            let outputs = ui::retrying(&format!("Run hook {name}"), async || {
                let running = ui::start_announced(&step_key(&name), format!("after {step}"));
                let outputs = {
                    // The hook may need the terminal, e.g. for a YubiKey PIN.
                    let _terminal = ui::suspend();
                    self.run(&name, step, target).await?
                };
                running.done("");
                Ok(outputs)
            })
            .await?;
            self.take_outputs(&name, step, outputs).await?;
            let total: usize = self.pending.iter().map(|f| f.contents.len()).sum();
            if total > MAX_FILES_BYTES {
                bail!(
                    "the hooks' files add up to {total} bytes; at most {MAX_FILES_BYTES} can go \
                     into the installed system this way"
                );
            }
        }
        Ok(())
    }

    /// Keeps what a hook produced, if it's not too late for it.
    async fn take_outputs(&mut self, name: &str, step: Step, outputs: Outputs) -> Result<()> {
        if let Some(value) = outputs.context {
            self.context.outputs.insert(name.to_string(), value);
        }
        if let Some(key) = outputs.seen_host_key {
            if step != Step::Boot {
                bail!(
                    "hook {name} wrote seen-host-key after `{step}`; only hooks after `boot` see it"
                );
            }
            self.seen_host_key = Some(key);
        }
        // Hooks can run in the caller's directory for a non-local flake.
        // That fallback is never a destination for repository writes.
        if !outputs.encrypted.is_empty()
            && metadata::local_flake_dir(&self.context.flake).as_ref() != Some(&self.dir)
        {
            bail!(
                "hook {name}: encrypted/ requires a local checkout of {}",
                self.context.flake
            );
        }
        for secret in &outputs.encrypted {
            let path = secret.path.trim_start_matches('/');
            let file = metadata::repo_path(&self.dir, path)?;
            let encrypted = crate::encrypt::encrypt(&self.recipients, &secret.contents)
                .with_context(|| format!("hook {name}: encrypted/{path}"))?;
            metadata::write_into_repo(&self.dir, &file, &encrypted).await?;
            info!(
                hook = name,
                path, "wrote an encrypted secret into the repository"
            );
        }
        if let Some(id) = outputs.id {
            match &self.context.id {
                Some(known) if *known != id => {
                    bail!("hook {name} says the id is {id}, but it is {known} already")
                }
                _ => self.context.id = Some(id),
            }
        }
        if let Some(key) = outputs.host_key {
            if step >= Step::HostKey {
                bail!(
                    "hook {name} wrote a host key after `{step}`, too late for the `host-key` \
                     step; order it before `host-key`"
                );
            }
            if self.host_key.replace(key).is_some() {
                bail!("hook {name} wrote a host key, but another hook already did");
            }
        }
        if !outputs.disk_keys.is_empty() && step > Step::Disks {
            bail!(
                "hook {name} wrote disk keys after `{step}`, but they are gathered once the \
                 disks are chosen; order it before `build`"
            );
        }
        for (path, key) in outputs.disk_keys {
            if self.disk_keys.insert(path.clone(), key).is_some() {
                bail!("hook {name} wrote a disk key for {path}, but another hook already did");
            }
        }
        // These hooks run after the pre-erase check but still before the
        // installed system has users and groups.
        if matches!(step, Step::Format | Step::Copy) {
            check_numeric_owners(&outputs.files)?;
        }
        self.pending.extend(outputs.files);
        Ok(())
    }

    /// Push mode: the host key a hook wrote, once.
    pub fn take_host_key(&mut self) -> Option<Zeroizing<Vec<u8>>> {
        self.host_key.take()
    }

    /// The disk keys hooks wrote, by path on the target.
    pub fn take_disk_keys(&mut self) -> BTreeMap<String, Zeroizing<Vec<u8>>> {
        std::mem::take(&mut self.disk_keys)
    }

    /// Checks the files waiting for `format` before asking to erase the
    /// disks. Leaves them queued for placement once the root is mounted.
    pub fn check_pending(
        &self,
        mounts: &[crate::system::Mount],
        configuration: &str,
    ) -> Result<()> {
        crate::persist::check_files(
            mounts,
            self.pending.iter().map(|file| file.path.as_str()),
            configuration,
        )?;
        check_numeric_owners(&self.pending)
    }

    /// The files hooks wrote that aren't in the installed system yet.
    pub fn take_files(&mut self) -> Vec<PlacedFile> {
        std::mem::take(&mut self.pending)
    }

    /// Every hook, the step it follows, and whether it ran.
    pub fn report(&self) -> serde_json::Value {
        self.schedule
            .all()
            .map(|(step, name)| {
                serde_json::json!({
                    "name": name,
                    "after": step.name(),
                    "ran": self.ran.contains(name),
                    "output": self.context.outputs.get(name),
                })
            })
            .collect()
    }
}

/// Named accounts can't be looked up until `nixos-install` has run.
fn check_numeric_owners(files: &[PlacedFile]) -> Result<()> {
    for file in files {
        for (kind, account) in [("user", &file.user), ("group", &file.group)] {
            if let Some(Account::Name(name)) = account {
                bail!(
                    "files.json: {} names {kind} {name:?} before the installed system has users \
                     and groups; use a numeric ID or write it in a hook after `install`",
                    file.path
                );
            }
        }
    }
    Ok(())
}

/// What a hook wrote into `$PIXIE_OUT`.
#[derive(Debug, Default)]
pub struct Outputs {
    /// `files/<path>`: for the installed system.
    pub files: Vec<PlacedFile>,
    /// `disk-keys/<path>`: for disko, at `<path>` on the target.
    pub disk_keys: BTreeMap<String, Zeroizing<Vec<u8>>>,
    /// `host-key`: the host's private key (push mode).
    pub host_key: Option<Zeroizing<Vec<u8>>>,
    /// `context.json`: for later hooks, and the result.
    pub context: Option<serde_json::Value>,
    /// `id`: the install's id.
    pub id: Option<String>,
    /// `encrypted/<path>`: for the repository at `<path>`, encrypted.
    pub encrypted: Vec<PlacedFile>,
    /// `seen-host-key`: the installed system's public host key, as a hook
    /// after `boot` saw it (with `bootCheck = "hooks"`).
    pub seen_host_key: Option<String>,
}

/// The largest `context.json` a hook may write.
const MAX_CONTEXT_BYTES: u64 = 1024 * 1024;

/// Reads a hook's output directory. Anything but `files/`, `disk-keys/`
/// and `host-key` is a mistake and refused.
pub fn collect_outputs(out: &Path) -> Result<Outputs> {
    let mut outputs = Outputs::default();
    let mut manifest = None;
    for entry in std::fs::read_dir(out).with_context(|| format!("reading {}", out.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        match name.to_str() {
            Some("files") => outputs.files.extend(collect_files(&entry.path())?),
            Some("files.json") if entry.file_type()?.is_file() => {
                manifest = Some(std::fs::read(entry.path())?);
            }
            Some("encrypted") => outputs.encrypted = collect_files(&entry.path())?,
            Some("seen-host-key") if entry.file_type()?.is_file() => {
                let key =
                    std::fs::read_to_string(entry.path()).context("seen-host-key is not UTF-8")?;
                outputs.seen_host_key = Some(key.trim().to_string());
            }
            Some("id") if entry.file_type()?.is_file() => {
                let id = std::fs::read_to_string(entry.path()).context("id is not UTF-8")?;
                let id = id.trim().to_string();
                crate::metadata::check_id(&id)?;
                outputs.id = Some(id);
            }
            Some("context.json") if entry.file_type()?.is_file() => {
                if entry.metadata()?.len() > MAX_CONTEXT_BYTES {
                    bail!("context.json is larger than {MAX_CONTEXT_BYTES} bytes");
                }
                let json = std::fs::read(entry.path())?;
                outputs.context =
                    Some(serde_json::from_slice(&json).context("context.json is not JSON")?);
            }
            Some("disk-keys") => {
                outputs.disk_keys = collect_files(&entry.path())?
                    .into_iter()
                    .map(|f| (f.path, f.contents))
                    .collect();
            }
            Some("host-key") if entry.file_type()?.is_file() => {
                outputs.host_key = Some(Zeroizing::new(std::fs::read(entry.path())?));
            }
            _ => bail!(
                "{}: a hook's outputs are files/, files.json, disk-keys/, host-key, \
                 context.json, id, encrypted/ and seen-host-key",
                name.to_string_lossy()
            ),
        }
    }
    if let Some(json) = manifest {
        apply_manifest(&mut outputs.files, &json).context("files.json")?;
    }
    Ok(outputs)
}

/// One entry of `$PIXIE_OUT/files.json`: what a file under `files/`, or a
/// directory, should be like in the installed system.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestEntry {
    /// Octal, e.g. `"0700"`.
    mode: Option<String>,
    user: Option<AccountSpec>,
    group: Option<AccountSpec>,
}

/// A user or group as `files.json` names it.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum AccountSpec {
    Id(u32),
    Name(String),
}

/// Applies `files.json` to `files`: modes and owners for the files listed,
/// and a directory for every other path listed.
pub fn apply_manifest(files: &mut Vec<PlacedFile>, json: &[u8]) -> Result<()> {
    let manifest: BTreeMap<String, ManifestEntry> = serde_json::from_slice(json).context(
        r#"expected {"/absolute/path": {"mode": "0700", "user": "name or id", "group": "name or id"}}"#,
    )?;
    for (path, entry) in manifest {
        let plain = path.starts_with('/')
            && path.len() > 1
            && Path::new(&path)
                .components()
                .skip(1)
                .all(|c| matches!(c, std::path::Component::Normal(_)));
        if !plain {
            bail!("{path:?} is not an absolute, plain path");
        }
        let mode = entry
            .mode
            .as_deref()
            .map(|mode| {
                u32::from_str_radix(mode, 8)
                    .ok()
                    .filter(|m| *m <= 0o777)
                    .with_context(|| format!("{path}: mode {mode:?} is not octal permission bits"))
            })
            .transpose()?;
        let account = |spec: Option<AccountSpec>| -> Result<Option<Account>> {
            Ok(match spec {
                None => None,
                Some(AccountSpec::Id(id)) => Some(Account::Id(id)),
                Some(AccountSpec::Name(name)) => {
                    let valid = name.len() <= 32
                        && name
                            .bytes()
                            .next()
                            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
                    if !valid {
                        bail!("{path}: {name:?} is not a user or group name");
                    }
                    Some(Account::Name(name))
                }
            })
        };
        let (user, group) = (account(entry.user)?, account(entry.group)?);
        if let Some(file) = files.iter_mut().find(|f| f.path == path) {
            if let Some(mode) = mode {
                file.mode = mode;
            }
            file.user = user;
            file.group = group;
        } else {
            files.push(PlacedFile {
                path,
                mode: mode.unwrap_or(0o755),
                directory: true,
                user,
                group,
                contents: Zeroizing::new(Vec::new()),
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(())
}

impl Runner {
    /// Runs one hook on the operator's terminal (its stdout goes to our
    /// stderr: our stdout is the result). Returns what it wrote.
    async fn run(&mut self, name: &str, step: Step, target: Option<Target<'_>>) -> Result<Outputs> {
        let (Some(hook), Some(program)) = (self.hooks.get(name), self.programs.get(name)) else {
            bail!("hook {name} was not resolved");
        };
        // Outputs may be secrets: in RAM only, until this attempt ends.
        let scratch = private_ram_dir()?;
        let mut json = serde_json::to_value(&self.context)?;
        if let Some(object) = json.as_object_mut() {
            object.insert("hook".into(), name.into());
            object.insert("step".into(), step.name().into());
        }
        let context_file = scratch.path().join("context.json");
        std::fs::write(&context_file, serde_json::to_vec_pretty(&json)?)
            .context("writing the hook's context")?;
        let out = scratch.path().join("out");
        std::fs::create_dir(&out).context("creating the hook's output directory")?;

        let mut command = tokio::process::Command::new(program);
        command
            .args(&hook.args)
            .current_dir(&self.dir)
            .env("PIXIE_CONTEXT", &context_file)
            .env("PIXIE_OUT", &out)
            .env("PIXIE_HOOK", name)
            .stdout(Stdio::from(std::io::stderr()));
        // This very binary, for `"$PIXIE" target exec`.
        if let Ok(pixie) = std::env::current_exe() {
            command.env("PIXIE", pixie);
        }
        let listener = match &target {
            Some(_) => {
                let socket = scratch.path().join("target.sock");
                command.env(target::SOCKET_ENV, &socket);
                Some(UnixListener::bind(&socket).context("listening for the hook's requests")?)
            }
            None => None,
        };
        let mut child = process::HookProcess::spawn(&mut command)
            .with_context(|| format!("running hook {name}"))?;
        self.ran.insert(name.to_string());
        child
            .foreground()
            .with_context(|| format!("giving hook {name} the terminal"))?;
        // Serves the hook's requests for the target until it exits.
        let status = loop {
            let accept = async {
                match &listener {
                    Some(listener) => listener.accept().await,
                    None => std::future::pending().await,
                }
            };
            let (request, _) = tokio::select! {
                status = child.wait() => break status,
                accepted = accept => accepted.context("accepting a request of the hook")?,
            };
            if let Some(target) = target {
                // Drain an in-flight reply even on normal hook exit, but
                // keep handling Ctrl-C while the target is busy.
                tokio::select! {
                    result = target::serve(request, target) => result?,
                    Err(error) = child.watch() => break Err(error),
                }
            }
        }
        .with_context(|| format!("running hook {name}"))?;
        if !status.success() {
            bail!("hook {name} failed ({status})");
        }
        collect_outputs(&out).with_context(|| format!("what hook {name} wrote"))
    }
}

/// The regular files under `root`, as files for the installed system (their
/// path relative to `root` becomes the absolute path there).
pub fn collect_files(root: &Path) -> Result<Vec<PlacedFile>> {
    let mut files = Vec::new();
    if !root.exists() {
        return Ok(files);
    }
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .collect::<std::io::Result<_>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)?;
            let relative = path
                .strip_prefix(root)
                .with_context(|| format!("{} is outside the outputs", path.display()))?;
            if meta.is_dir() {
                dirs.push(path);
            } else if meta.is_file() {
                let Some(relative) = relative.to_str() else {
                    bail!("{} is not UTF-8", relative.display());
                };
                files.push(PlacedFile::file(
                    format!("/{relative}"),
                    meta.permissions().mode() & 0o777,
                    Zeroizing::new(std::fs::read(&path)?),
                ));
            } else {
                bail!(
                    "{}: only regular files can go into the installed system",
                    relative.display()
                );
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}
