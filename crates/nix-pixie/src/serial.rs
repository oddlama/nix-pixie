//! Handing a controller's code to a target over a serial port
//! (`--serial`): its status terminal (`nix-pixie console --plain` or
//! `--json`, e.g. on a USB gadget's serial port) takes `code CODE`.
//!
//! The port may not be there yet (the device is still booting), may go
//! away and come back (the host enumerates it anew), and drops what is
//! written while nobody reads at the other end. So the code goes again
//! until the target answers it.
//!
//! The port is ours alone while we use it (`TIOCEXCL`): two readers split
//! what arrives between them, and each misses what the other got.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use nix_pixie_proto::code::Code;
use rustix::fs::{Mode, OFlags};
use rustix::termios::{self, ControlModes, OptionalActions, Termios};
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

/// How long to wait for the target's answer before writing again.
const ANSWER_WAIT: Duration = Duration::from_secs(3);
/// The pause before looking for a port that isn't there.
const PORT_WAIT: Duration = Duration::from_millis(500);

/// The port is non-blocking. Wait in the pairing future, never in a
/// blocking worker that would keep writing after pairing ends.
const IO_WAIT: Duration = Duration::from_millis(25);

/// Hands `code` to the target at `port`. Dropping this future closes the
/// port, even in the middle of a write or while waiting for an answer.
pub async fn hand_over(port: &Path, code: Code) -> Result<()> {
    let (mut waiting, mut shared, mut busy) = (false, false, false);
    // End whatever was half typed there and ask for the status again.
    let command = format!("\r\ncode {code}\r\n");
    loop {
        match exchange(port, command.as_bytes()).await {
            Ok(answer) => {
                let answer = crate::net::sanitise(&answer, 200);
                match answer.as_str() {
                    "waiting for the controller with that code"
                    | "already waiting for the controller with that code" => {
                        info!(port = %port.display(), %answer, "handed the code over the serial port");
                        return Ok(());
                    }
                    text if text.contains("try again")
                        || text.starts_with("connecting to the agent")
                        || text.starts_with("reading the agent's answer")
                        || text == "the agent is shutting down" =>
                    {
                        if !busy {
                            warn!(port = %port.display(), %answer, "target not ready; trying again");
                            busy = true;
                        }
                    }
                    _ => bail!("{}: target refused the code: {answer}", port.display()),
                }
            }
            Err(e) if e.is::<Shared>() && !shared => {
                warn!(port = %port.display(), "{e:#}; waiting for it to be ours alone");
                shared = true;
            }
            Err(_) if !waiting && !port.exists() => {
                info!(port = %port.display(), "waiting for the serial port to show up");
                waiting = true;
            }
            Err(e) => debug!(port = %port.display(), "{e:#}"),
        }
        sleep(PORT_WAIT).await;
    }
}

/// Keep the port open across retries: it drops answers while closed.
async fn exchange(port: &Path, command: &[u8]) -> Result<String> {
    let mut tty = open(port).await?;
    let mut pending = Vec::new();
    loop {
        timeout(ANSWER_WAIT, write_all(&mut tty.file, command))
            .await
            .context("the serial port takes nothing")??;
        if let Ok(answer) = timeout(ANSWER_WAIT, await_answer(&mut tty.file, &mut pending)).await {
            return answer;
        }
        debug!(port = %port.display(), "no answer within {} s; again", ANSWER_WAIT.as_secs());
    }
}

async fn await_answer(file: &mut File, pending: &mut Vec<u8>) -> Result<String> {
    let mut buf = [0; 1024];
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => bail!("the port closed"),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                sleep(IO_WAIT).await;
                continue;
            }
            Err(e) => return Err(e).context("reading the serial port"),
        };
        pending.extend_from_slice(buf.get(..n).unwrap_or_default());
        while let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            if let Some(answer) = answer(line) {
                return Ok(answer);
            }
        }
        if pending.len() > 64 * 1024 {
            bail!("unterminated line from the serial port");
        }
        // Even a continuously readable port mustn't starve the deadline.
        tokio::task::yield_now().await;
    }
}

/// An exclusive port. Closing our descriptor alone doesn't clear TIOCEXCL
/// while another opener (including a PTY master) still holds the terminal.
struct Port {
    file: File,
    saved: Option<Termios>,
}

impl Drop for Port {
    fn drop(&mut self) {
        if let Some(saved) = &self.saved {
            let _ = termios::tcsetattr(&self.file, OptionalActions::Now, saved);
        }
        let _ = termios::ioctl_tiocnxcl(&self.file);
    }
}

/// The port, raw, ignoring the modem's carrier line: a USB gadget's
/// doesn't report one reliably. Never our controlling terminal.
async fn open(port: &Path) -> Result<Port> {
    let meta = std::fs::metadata(port).with_context(|| format!("{}", port.display()))?;
    // Opening a path that isn't there yet, or a device's symlink udev hasn't
    // made, mustn't create a file instead.
    if !meta.file_type().is_char_device() {
        bail!("{} is not a serial port (yet)", port.display());
    }
    let fd = rustix::fs::open(
        port,
        OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .with_context(|| format!("opening {}", port.display()))?;
    let file = File::from(fd);
    if termios::tcgetpgrp(&file).is_ok() {
        bail!("{} is our controlling terminal", port.display());
    }
    // Nobody opens it after us (but root), then nobody else may have it.
    termios::ioctl_tiocexcl(&file)
        .with_context(|| format!("making {} ours alone", port.display()))?;
    let mut tty = Port { file, saved: None };
    let rdev = tty.file.metadata()?.rdev();
    let others = tokio::task::spawn_blocking(move || openers(rdev))
        .await
        .context("checking who has the serial port open")?;
    if !others.is_empty() {
        return Err(Shared {
            port: port.to_path_buf(),
            others,
        }
        .into());
    }
    let mut settings = termios::tcgetattr(&tty.file)
        .with_context(|| format!("reading the settings of {}", port.display()))?;
    tty.saved = Some(settings.clone());
    settings.make_raw();
    settings.control_modes |= ControlModes::CLOCAL | ControlModes::CREAD;
    termios::tcsetattr(&tty.file, OptionalActions::Now, &settings)
        .with_context(|| format!("setting up {}", port.display()))?;
    Ok(tty)
}

/// Another process has the port open: it would read some of the answer.
#[derive(Debug, thiserror::Error)]
#[error(
    "{} is open in {} as well, which would read some of what the target writes",
    port.display(),
    others.join(", ")
)]
struct Shared {
    port: PathBuf,
    others: Vec<String>,
}

/// Other processes that have the terminal `rdev` open (`pid (name)`), of
/// those this one may look at: its user's, or all of them as root.
#[must_use]
pub fn openers(rdev: u64) -> Vec<String> {
    let me = std::process::id().to_string();
    let mut found = Vec::new();
    for process in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let pid = process.file_name().to_string_lossy().into_owned();
        if pid == me || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        let has_it = fds.flatten().any(|fd| {
            std::fs::metadata(fd.path())
                .is_ok_and(|m| m.file_type().is_char_device() && m.rdev() == rdev)
        });
        if has_it {
            let name = std::fs::read_to_string(process.path().join("comm")).unwrap_or_default();
            found.push(format!("{pid} ({})", name.trim()));
        }
    }
    found
}

async fn write_all(file: &mut File, mut bytes: &[u8]) -> Result<()> {
    while !bytes.is_empty() {
        match file.write(bytes) {
            Ok(0) => bail!("the port closed"),
            Ok(n) => bytes = bytes.get(n..).unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => sleep(IO_WAIT).await,
            Err(e) => return Err(e).context("writing to the serial port"),
        }
    }
    Ok(())
}

/// The target's answer to `code`, from a line of its status terminal:
/// `> code: text` (`--plain`), or an `answer` event for it (`--json`).
/// Answers to anything else are someone else's.
#[must_use]
pub fn answer(line: &str) -> Option<String> {
    if let Some(text) = line.strip_prefix("> code: ") {
        return Some(text.to_string());
    }
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    if value.get("event")?.as_str()? != "answer" || value.get("command")?.as_str()? != "code" {
        return None;
    }
    Some(value.get("text")?.as_str()?.to_string())
}
