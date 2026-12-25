//! Controller lifetime, including what happens after the last event. Keep
//! the PTY open until the process exits: closing it can mask a stuck task.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::fs::OFlags;
use rustix::termios;
use serde_json::Value;

const PIXIE: &str = env!("CARGO_BIN_EXE_nix-pixie");

/// Private working directory, identity and event log for one invocation.
struct Run(PathBuf);

impl Run {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("pixie-lifecycle-{}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn controller(&self, command: &str) -> Command {
        let mut cmd = Command::new(PIXIE);
        cmd.current_dir(&self.0)
            .env("TOKIO_WORKER_THREADS", "2")
            .args([
                "controller",
                command,
                "--identity",
                "identity",
                "--events",
                "events",
            ])
            .stderr(Stdio::piped());
        cmd
    }

    fn check(&self, mut child: Child, code: i32, phase: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(3);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("controller failed to exit");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{log}");
        let events = fs::read_to_string(self.0.join("events")).unwrap();
        let last: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
        assert_eq!(last["event"], "exit", "{events}");
        assert_eq!(last["code"], code, "{events}");
        assert_eq!(last["phase"], phase, "{events}");
        log.into_owned()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Master and path to the slave. Use Python's PTY setup where available
/// (3.13+), without adding a dependency or unsafe ioctls to the tests.
fn pty() -> Option<(File, String)> {
    let setup = "import os, sys
if not hasattr(os, 'unlockpt'):
    sys.exit(77)
os.unlockpt(0)
print(os.ptsname(0))";
    let master = File::options()
        .read(true)
        .write(true)
        .custom_flags((OFlags::NOCTTY | OFlags::NONBLOCK).bits().cast_signed())
        .open("/dev/ptmx")
        .unwrap();
    let setup = Command::new("python3")
        .args(["-c", setup])
        .stdin(master.try_clone().unwrap())
        .output();
    match setup {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Ok(result) if result.status.code() == Some(77) => {}
        result => {
            let output = result.unwrap();
            assert!(output.status.success(), "{output:?}");
            return Some((
                master,
                String::from_utf8(output.stdout).unwrap().trim().into(),
            ));
        }
    }
    eprintln!("skipping PTY test: needs python3 >= 3.13");
    None
}

fn read_until(tty: &mut File, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut text = String::new();
    while !text.contains(expected) {
        let mut buf = [0; 1024];
        match tty.read(&mut buf) {
            Ok(n) => text.push_str(&String::from_utf8_lossy(buf.get(..n).unwrap())),
            // EIO until the controller opens the slave.
            Err(e)
                if e.kind() == ErrorKind::WouldBlock
                    || e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => {}
            Err(e) => panic!("reading PTY: {e}"),
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected:?}; got {text:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn silent_serial_port_is_released_at_pairing_timeout() {
    let Some((mut master, port)) = pty() else {
        return;
    };
    let before = termios::tcgetattr(&master).unwrap();
    let run = Run::new();
    let child = run
        .controller("pair")
        .args(["--target", "127.0.0.1", "--serial", &port, "--timeout", "1"])
        .spawn()
        .unwrap();
    read_until(&mut master, "code ");
    run.check(child, 3, "pairing");
    let reopened = File::open(&port).expect("TIOCEXCL was not released");
    assert_eq!(
        termios::tcgetattr(&reopened).unwrap().local_modes,
        before.local_modes
    );
}

#[test]
fn busy_serial_agent_is_retried_but_a_refusal_ends_pairing() {
    let Some((mut master, port)) = pty() else {
        return;
    };
    let run = Run::new();
    let child = run
        .controller("pair")
        .args(["--target", "127.0.0.1", "--serial", &port])
        .spawn()
        .unwrap();
    read_until(&mut master, "code ");
    master
        .write_all(b"> code: the agent is busy; try again\n")
        .unwrap();
    read_until(&mut master, "code ");
    master.write_all(b"> code: invalid code\n").unwrap();
    let log = run.check(child, 3, "pairing");
    assert!(
        log.contains("target refused the code: invalid code"),
        "{log}"
    );
    assert!(!log.contains("handed the code"), "{log}");
}
