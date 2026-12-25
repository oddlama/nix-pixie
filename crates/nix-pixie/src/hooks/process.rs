//! A hook is one job, including the programs its script starts. Only the
//! hook's group is ours to signal, never the controller's or the terminal's.

use std::fs::File;
use std::process::ExitStatus;

use anyhow::{Context, Result, bail};
use nix::sys::signal::{SigSet, SigmaskHow, Signal::SIGTSTP, Signal::SIGTTOU, raise};
use rustix::io::{Errno, retry_on_intr};
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions as Wait, WaitIdStatus, getpgrp, kill_process_group, waitid,
};
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcgetpgrp, tcsetattr, tcsetpgrp};
use tokio::process::{Child, Command};
use tokio::signal::unix::{self, SignalKind};

/// Owns the group until its leader is reaped. Dropping an unfinished
/// attempt (including a timeout or target error) cancels the entire job.
pub(super) struct HookProcess {
    child: Child,
    group: Pid,
    tty: Option<(File, Termios)>,
    changes: unix::Signal,
}

impl HookProcess {
    pub(super) fn spawn(command: &mut Command) -> Result<Self> {
        let changes = unix::signal(SignalKind::child()).context("listening for hook status")?;
        let tty = File::open("/dev/tty")
            .ok()
            .filter(|tty| tcgetpgrp(tty) == Ok(getpgrp()))
            .map(|tty| tcgetattr(&tty).map(|modes| (tty, modes)))
            .transpose()
            .context("saving terminal settings for the hook")?;
        let child = command.process_group(0).kill_on_drop(true).spawn()?;
        // process_group(0) makes the child's PID its own PGID before exec.
        // Never pass 1 to killpg: kill(-1, ...) is a broadcast.
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
            .filter(|&pid| !pid.is_init() && pid != getpgrp())
            .context("invalid process group for hook")?;
        Ok(Self {
            child,
            group,
            tty,
            changes,
        })
    }

    pub(super) fn foreground(&self) -> Result<()> {
        if let Some((tty, _)) = &self.tty {
            hand_over(tty, getpgrp(), self.group)?;
        }
        Ok(())
    }

    fn reclaim(&self, cancelled: bool) -> Result<()> {
        let Some((tty, modes)) = &self.tty else {
            return Ok(());
        };
        let reclaimed =
            hand_over(tty, self.group, getpgrp()).context("reclaiming the hook's terminal")?;
        if reclaimed && cancelled {
            // A killed PIN prompt can't turn echo back on itself.
            tcsetattr(tty, OptionalActions::Now, modes).context("restoring terminal settings")?;
        }
        Ok(())
    }

    pub(super) async fn wait(&mut self) -> Result<ExitStatus> {
        let aborted = self.watch().await?.terminating_signal().is_some();
        if aborted {
            self.kill_group();
        }
        self.reclaim(aborted)?;
        self.child
            .try_wait()?
            .context("hook exit status disappeared")
    }

    /// Handle job control and Ctrl-C without reaping. An interrupted shell
    /// may leave children ignoring SIGINT; its PID pins the PGID against reuse.
    pub(super) async fn watch(&mut self) -> Result<WaitIdStatus> {
        let mut options = Wait::EXITED | Wait::NOHANG | Wait::NOWAIT;
        if self.tty.is_some() {
            options |= Wait::STOPPED;
        }
        loop {
            let Some(status) = retry_on_intr(|| waitid(WaitId::Pid(self.group), options))? else {
                self.changes
                    .recv()
                    .await
                    .context("lost hook status notifications")?;
                continue;
            };
            if status.stopped() {
                // Consume only the stop, never a concurrent exit.
                let stop = retry_on_intr(|| {
                    waitid(WaitId::Pid(self.group), Wait::STOPPED | Wait::NOHANG)
                })?;
                if let Some(signal) = stop.and_then(|s| s.stopping_signal()) {
                    self.stopped(signal)?;
                }
                continue;
            }
            // Ctrl-C now goes to the foreground hook instead of the controller.
            if self.tty.is_some()
                && (status.terminating_signal() == Some(Signal::INT.as_raw())
                    || status.exit_status() == Some(130))
            {
                crate::exit::interrupted();
                bail!("interrupted");
            }
            return Ok(status);
        }
    }

    fn stopped(&self, stop: i32) -> Result<()> {
        if stop == Signal::STOP.as_raw() {
            return Ok(());
        }
        // An early read or write can race the initial handover. Once
        // foreground, just resume. Otherwise propagate the job-control stop
        // to the shell, including another read after `bg` instead of `fg`.
        if let Some((tty, _)) = &self.tty
            && (stop == Signal::TSTP.as_raw() || tcgetpgrp(tty)? != self.group)
        {
            self.reclaim(false)?;
            // Stop this thread before it can attempt the next handover.
            raise(SIGTSTP)?;
            self.foreground()?;
        }
        kill_process_group(self.group, Signal::CONT)?;
        Ok(())
    }

    fn kill_group(&self) {
        if let Err(error) = kill_process_group(self.group, Signal::KILL)
            && error != Errno::SRCH
        {
            tracing::warn!(group = %self.group, %error, "could not stop hook processes");
        }
    }
}

impl Drop for HookProcess {
    fn drop(&mut self) {
        if self.child.id().is_some() {
            self.kill_group();
            if let Err(error) = self.reclaim(true) {
                tracing::warn!(%error, "could not reclaim the hook's terminal");
            }
        }
    }
}

fn hand_over(tty: &File, from: Pid, to: Pid) -> Result<bool> {
    if tcgetpgrp(tty)? != from {
        return Ok(false);
    }
    // Reclaiming the terminal from the background would stop our group.
    // Block SIGTTOU on this thread only, with no await or spawn in between.
    let previous = SigSet::from(SIGTTOU).thread_swap_mask(SigmaskHow::SIG_BLOCK)?;
    let result = retry_on_intr(|| tcsetpgrp(tty, to));
    previous.thread_set_mask()?;
    result?;
    Ok(true)
}
