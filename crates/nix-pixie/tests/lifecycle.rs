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
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::fs::OFlags;
use rustix::process::{Pid, Signal, kill_process};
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
        self.configure(Command::new(PIXIE), command)
    }

    fn configure(&self, mut cmd: Command, command: &str) -> Command {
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

    fn wait_for_file(&self, child: &mut Child, name: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(text) = fs::read_to_string(self.0.join(name))
                && !text.is_empty()
            {
                return text;
            }
            assert!(
                child.try_wait().unwrap().is_none(),
                "controller exited before {name}"
            );
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("controller did not reach {name}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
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
    let Ok(master) = File::options()
        .read(true)
        .write(true)
        .custom_flags((OFlags::NOCTTY | OFlags::NONBLOCK).bits().cast_signed())
        .open("/dev/ptmx")
    else {
        eprintln!("skipping PTY test: no /dev/ptmx");
        return None;
    };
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

fn read_until(tty: &mut File, expected: &str) -> String {
    read_through(tty, expected, "")
}

fn read_through(tty: &mut File, expected: &str, end: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut bytes = Vec::new();
    loop {
        let mut buf = [0; 4096];
        match tty.read(&mut buf) {
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            // EIO until the controller opens the slave.
            Err(e)
                if e.kind() == ErrorKind::WouldBlock
                    || e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => {}
            Err(e) => panic!("reading PTY: {e}"),
        }
        let text = String::from_utf8_lossy(&bytes);
        if text
            .split_once(expected)
            .is_some_and(|(_, tail)| tail.contains(end))
        {
            return text.into_owned();
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected:?} through {end:?}; got {text:?}"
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

fn signal(child: &Child, signal: Signal) {
    kill_process(Pid::from_raw(child.id().cast_signed()).unwrap(), signal).unwrap();
}

#[test]
fn interrupting_initial_eval_stops_nix_and_reports_checking() {
    for (command, interrupt) in [("pair", Signal::INT), ("install", Signal::TERM)] {
        let run = Run::new();
        let nix = run.0.join("nix");
        fs::write(&nix, "#!/bin/sh\necho $$ > evaluating\nexec sleep 15\n").unwrap();
        fs::set_permissions(&nix, fs::Permissions::from_mode(0o700)).unwrap();
        let mut child = run
            .controller(command)
            .env(
                "PATH",
                format!("{}:{}", run.0.display(), std::env::var("PATH").unwrap()),
            )
            .args(["--flake", "."])
            .spawn()
            .unwrap();
        let pid: u32 = run
            .wait_for_file(&mut child, "evaluating")
            .trim()
            .parse()
            .unwrap();
        signal(&child, interrupt);
        run.check(child, 130, "checking");
        // A killed child can briefly remain as a zombie until reaped.
        assert!(
            fs::read(format!("/proc/{pid}/cmdline"))
                .unwrap_or_default()
                .is_empty(),
            "nix still running"
        );
    }
}

#[test]
fn stopping_serve_is_an_interrupt_not_a_success() {
    let run = Run::new();
    let mut child = run
        .controller("serve")
        .args(["--target", "127.0.0.1", "--code-file", "code"])
        .spawn()
        .unwrap();
    run.wait_for_file(&mut child, "code");
    signal(&child, Signal::TERM);
    run.check(child, 130, "other");
}

/// Give a subprocess its own controlling terminal, never the tester's.
fn session(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new("python3");
    cmd.args([
        "-c",
        "import os,sys,fcntl,termios
os.setsid()
fcntl.ioctl(0, termios.TIOCSCTTY, 0)
os.execv(sys.argv[1], sys.argv[1:])",
    ])
    .arg(program);
    cmd
}

#[test]
fn interrupting_the_editor_restores_the_terminal_without_another_key() {
    for interrupt in [None, Some(Signal::INT), Some(Signal::TERM)] {
        let Some((mut master, port)) = pty() else {
            return;
        };
        let run = Run::new();
        let slave = File::options().read(true).write(true).open(port).unwrap();
        let before = termios::tcgetattr(&slave).unwrap();
        let child = run
            .configure(session(PIXIE), "pair")
            .args(["--target", "127.0.0.1"])
            .env("TERM", "xterm")
            .stdin(slave.try_clone().unwrap())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        read_until(&mut master, "Code shown on the target");
        assert!(
            !termios::tcgetattr(&slave)
                .unwrap()
                .local_modes
                .contains(termios::LocalModes::ICANON)
        );
        match interrupt {
            Some(sig) => signal(&child, sig),
            None => master.write_all(b"\x03").unwrap(),
        }
        run.check(child, 130, "checking");
        let after = termios::tcgetattr(&slave).unwrap();
        assert_eq!(before.local_modes, after.local_modes);
        assert_eq!(before.input_modes, after.input_modes);
        assert_eq!(before.output_modes, after.output_modes);
    }
}

/// The parent wakes this task after it sees the partially edited answer.
async fn background_output() {
    use nix_pixie::ui;
    while !std::path::Path::new("emit").exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    writeln!(ui::log_writer(), "background one\nbackground two").unwrap();
    ui::note(&["background notice".into()]);
    ui::print_result("background result");
    ui::start_announced("background step", "").done("");
    fs::write("emitted", "yes").unwrap();
}

async fn run_prompt(case: &str) {
    use nix_pixie::{secrets, ui};
    ui::init();
    nix_pixie::events::open(std::path::Path::new("events")).unwrap();
    let before = termios::tcgetattr(std::io::stdin()).unwrap();
    let task = tokio::spawn(background_output());
    match case {
        "code" | "hint" => {
            let nearby = ui::code::Nearby::from([(482_913, "target".into())]);
            let code =
                ui::code::ask_target_code(std::sync::Arc::new(std::sync::Mutex::new(nearby)))
                    .await
                    .unwrap();
            assert_eq!(code.to_string(), "482913-acid-acorn-acre");
        }
        "secret" | "cancel" => {
            let need = secrets::Need {
                path: "/tmp/key".into(),
                users: vec!["vault".into()],
                kind: secrets::Kind::Passphrase { min: 1, max: None },
            };
            let gather = secrets::gather(vec![need], std::collections::BTreeMap::new());
            tokio::select! {
                answer = gather => {
                    assert_eq!(case, "secret");
                    assert_eq!(&*answer.unwrap()[0].contents, "Hîdden".as_bytes());
                }
                () = async {
                    while !std::path::Path::new("cancel").exists() {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                } => assert_eq!(case, "cancel"),
            }
        }
        "hook" => {
            let _terminal = ui::suspend();
            eprint!("Hook: ");
            let mut answer = String::new();
            tokio::io::AsyncBufReadExt::read_line(
                &mut tokio::io::BufReader::new(tokio::io::stdin()),
                &mut answer,
            )
            .await
            .unwrap();
            assert_eq!(answer, "yes\n");
        }
        _ => {
            ui::show(vec!["disk A".into(), "disk B".into(), "disk C".into()]);
            assert_eq!(ui::ask("Approve? ").await.as_deref(), Some("yes"));
        }
    }
    task.await.unwrap();
    ui::finish();
    let after = termios::tcgetattr(std::io::stdin()).unwrap();
    assert_eq!(before.local_modes, after.local_modes);
    for code in [
        termios::SpecialCodeIndex::VMIN,
        termios::SpecialCodeIndex::VTIME,
    ] {
        assert_eq!(before.special_codes[code], after.special_codes[code]);
    }
    eprintln!("prompt finished");
}

#[tokio::test]
async fn output_during_input_preserves_the_prompt_answer_and_cursor() {
    const CASE: &str = "PIXIE_TEST_PROMPT";
    if let Ok(case) = std::env::var(CASE) {
        return run_prompt(&case).await;
    }
    for case in [
        "code", "hint", "answer", "small", "secret", "cancel", "dumb", "hook",
    ] {
        check_prompt(CASE, case);
    }
}

fn prompt_child(run: &Run, port: &str, variable: &str, case: &str) -> Child {
    let slave = File::options().read(true).write(true).open(port).unwrap();
    termios::tcsetwinsize(
        &slave,
        termios::Winsize {
            ws_row: if case == "small" { 4 } else { 24 },
            ws_col: 60,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    session(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "output_during_input_preserves_the_prompt_answer_and_cursor",
            "--nocapture",
        ])
        .env(variable, case)
        .env("NO_COLOR", if case == "hint" { "" } else { "1" })
        .env("TERM", if case == "dumb" { "dumb" } else { "xterm" })
        .current_dir(&run.0)
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap()
}

fn check_prompt(variable: &str, case: &str) {
    let Some((mut master, port)) = pty() else {
        return;
    };
    let run = Run::new();
    let mut child = prompt_child(&run, &port, variable, case);
    let (question, keys, visible, rest) = match case {
        "code" => (
            "Code shown on the target: ",
            "482\taci\taco\tacr\x1b[D",
            "482913-acid-acorn-acr",
            "\x1b[C\t\r",
        ),
        "hint" => (
            "Code shown on the target: ",
            "482\taci\taco\tzzz\r\x7f\x7f\x7facr",
            "482913-acid-acorn-acr\x1b[2me\x1b[0m",
            "\t\r",
        ),
        "secret" | "cancel" => (
            "Passphrase for vault (/tmp/key): ",
            "Hîdd",
            "",
            "en\rHîdden\r",
        ),
        "hook" => ("Hook: ", "ye", "ye", "s\r"),
        "dumb" => ("Approve? ", "ye", "ye", "s\r"),
        _ => ("Approve? ", "ys\x1b[D", "ys", "e\r"),
    };
    let mut transcript = read_until(&mut master, question);
    master.write_all(keys.as_bytes()).unwrap();
    if !visible.is_empty() {
        transcript += &read_until(&mut master, visible);
    }
    let label = match case {
        "hint" => {
            assert!(
                transcript.contains("`zzz` is not a code word"),
                "{transcript:?}"
            );
            format!("\x1b[1m{question}\x1b[0m")
        }
        "code" => {
            let mut size = termios::tcgetwinsize(&master).unwrap();
            size.ws_col = 34; // Answer no longer fits beside the question.
            termios::tcsetwinsize(&master, size).unwrap();
            let label = format!("{question}\x1b[K\r\n");
            transcript += &read_through(&mut master, &label, visible);
            label
        }
        _ => question.to_string(),
    };
    fs::write(run.0.join("emit"), "").unwrap();
    run.wait_for_file(&mut child, "emitted");
    if !matches!(case, "dumb" | "hook") {
        transcript += &check_redraw(&mut master, &label, visible);
    }
    if case == "cancel" {
        fs::write(run.0.join("cancel"), "").unwrap();
    } else {
        master.write_all(rest.as_bytes()).unwrap();
    }
    transcript += &read_until(&mut master, "prompt finished");
    assert!(child.wait().unwrap().success(), "{case}: {transcript:?}");
    assert!(!transcript.contains("Hîdd"), "{case}: {transcript:?}");
    let events = fs::read_to_string(run.0.join("events")).unwrap();
    assert!(
        !events.contains("Hîdd") && !events.contains("482913") && !events.contains("zzz"),
        "{events}"
    );
    if matches!(case, "dumb" | "hook") {
        assert!(
            transcript.contains(&format!("{question}yes\r\nbackground one")),
            "{case}: {transcript:?}"
        );
    }
    if case == "small" {
        assert!(
            transcript.contains("disk A\r\ndisk B\r\ndisk C\r\nApprove? "),
            "{transcript:?}"
        );
    }
}

/// Each individual update must put the cursor back, not just the last one.
fn check_redraw(master: &mut File, label: &str, visible: &str) -> String {
    let output = read_through(master, "background step", "\x1b[?2026l");
    let prompt = format!(
        "{label}{visible}\x1b[K\x1b[J{}",
        if visible.is_empty() { "" } else { "\x1b[1D" }
    );
    for marker in [
        "background two",
        "background notice",
        "background result",
        "background step",
    ] {
        let (_, after) = output
            .split_once(marker)
            .unwrap_or_else(|| panic!("{output:?}"));
        let frame = after.split("\x1b[?2026l").next().unwrap();
        assert!(frame.ends_with(&prompt), "{frame:?} expected {prompt:?}");
    }
    output
}

/// The controller side of the PTY, run in a separate session by the test below.
async fn run_interactive_hook(case: &str) {
    use nix_pixie::hooks::{Context, Runner, Step};
    use nix_pixie::metadata::Hook;
    use rustix::process::getpgrp;

    let hook = Hook {
        command: "sh".into(),
        args: vec![
            "-c".into(),
            r#"test -t 0 && test -t 1 && test -t 2 || exit 1
            echo $$ > leader
            stty -echo || exit 1
            printf 'hook input: '
            read -r answer || exit 1
            stty echo
            echo "$answer" > "$PIXIE_OUT/id""#
                .into(),
        ],
        after: vec![],
        before: vec![],
    };
    let mut runner = Runner::new(
        [("ask".into(), hook)].into(),
        [("ask".into(), "sh".into())].into(),
        ".".into(),
        Context::default(),
    )
    .unwrap();
    let before = termios::tcgetattr(std::io::stdin()).unwrap();
    assert_eq!(termios::tcgetpgrp(std::io::stdin()).unwrap(), getpgrp());
    tokio::select! {
        biased;
        () = nix_pixie::shutdown_signal() => assert_eq!(case, "cancel"),
        result = runner.after(Step::Approve, None) => {
            if case == "interrupt" {
                assert!(result.is_err());
                assert_eq!(nix_pixie::exit::failure(), 130);
            } else {
                result.unwrap();
                assert_eq!(runner.context.id.as_deref(), Some("answer"));
            }
        }
        () = tokio::time::sleep(Duration::from_secs(2)) => panic!("hook stuck"),
    }
    assert_eq!(termios::tcgetpgrp(std::io::stdin()).unwrap(), getpgrp());
    assert_eq!(
        termios::tcgetattr(std::io::stdin()).unwrap().local_modes,
        before.local_modes
    );
    eprintln!("controller foreground again");
}

#[tokio::test]
async fn interactive_hook_gets_and_returns_the_foreground_terminal() {
    const CASE: &str = "PIXIE_TEST_INTERACTIVE_HOOK";
    if let Ok(case) = std::env::var(CASE) {
        return run_interactive_hook(&case).await;
    }
    for case in ["input", "cancel", "interrupt"] {
        let Some((mut master, port)) = pty() else {
            return;
        };
        let run = Run::new();
        let slave = File::options().read(true).write(true).open(port).unwrap();
        let mut child = session(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "interactive_hook_gets_and_returns_the_foreground_terminal",
                "--nocapture",
            ])
            .env(CASE, case)
            .current_dir(&run.0)
            .stdin(slave.try_clone().unwrap())
            .stderr(slave)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        // The hook's stdout, unlike the controller's, goes to the terminal.
        read_until(&mut master, "hook input: ");
        let leader: i32 = run
            .wait_for_file(&mut child, "leader")
            .trim()
            .parse()
            .unwrap();
        assert_eq!(termios::tcgetpgrp(&master).unwrap().as_raw_pid(), leader);
        match case {
            "cancel" => signal(&child, Signal::TERM),
            "interrupt" => master.write_all(b"\x03").unwrap(),
            _ => master.write_all(b"answer\n").unwrap(),
        }
        read_until(&mut master, "controller foreground again");
        assert!(child.wait().unwrap().success());
    }
}
