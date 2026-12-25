//! Typing a pairing code on the controller's terminal. Words complete with
//! Tab and are checked as they are typed, and an invalid code is refused on
//! Enter without losing what was typed. Unlike `--code`, the code never
//! shows up in the shell's history or the process list.
//!
//! Completion only uses public things: the wordlist, and the nameplates of
//! targets nearby, which they announce anyway. It reveals nothing about the
//! code. Nothing typed is kept: there is no history.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::File;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use nix_pixie_proto::code::{Code, WORDS, completions};
use rustix::termios::{self, OptionalActions, Termios};
use rustyline::completion::{Completer, Pair};
use rustyline::error::{ReadlineError, Signal};
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::Hinter;
use rustyline::history::DefaultHistory;
use rustyline::validate::{ValidationContext, ValidationResult, Validator};
use rustyline::{Behavior, CompletionType, Config, Context, Editor};

/// What the code needs besides its words.
pub const NAMEPLATE_NEEDED: &str =
    "target codes start with the number shown on the target, e.g. 482913-acid-acorn-acre";

/// What a token of a typed code is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    Nameplate,
    /// The start (or all) of at least one word.
    Word,
    /// No word starts like this.
    Unknown,
}

fn is_separator(c: char) -> bool {
    !(c.is_ascii_alphanumeric() || c == ';')
}

fn kind(token: &str) -> Token {
    if token.bytes().all(|b| b.is_ascii_digit()) {
        Token::Nameplate
    } else if completions(token).is_empty() {
        Token::Unknown
    } else {
        Token::Word
    }
}

/// The token the cursor at `pos` is in, and where it starts.
fn current(line: &str, pos: usize) -> (usize, &str) {
    let before = line.get(..pos).unwrap_or(line);
    let start = before.rfind(is_separator).map_or(0, |i| i + 1);
    (start, before.get(start..).unwrap_or_default())
}

/// Targets nearby that show a code: nameplate and label.
pub type Nearby = BTreeMap<u32, String>;

/// What a Tab at `pos` may complete to, where it goes, and how each is
/// listed: the nameplates of targets `nearby` at the start, words after.
/// Each ends with a `-` unless it is the code's last word.
#[must_use]
pub fn complete(line: &str, pos: usize, nearby: &Nearby) -> (usize, Vec<(String, String)>) {
    let (start, token) = current(line, pos);
    if start == 0 && kind(token) == Token::Nameplate {
        let found = nearby
            .iter()
            .filter(|(nameplate, _)| nameplate.to_string().starts_with(token))
            .map(|(nameplate, label)| (format!("{nameplate}-"), format!("{nameplate}  {label}")))
            .collect();
        return (start, found);
    }
    if token.is_empty() || kind(token) == Token::Nameplate {
        return (start, Vec::new());
    }
    let words_before = line
        .get(..start)
        .unwrap_or_default()
        .split(is_separator)
        .filter(|t| !t.is_empty() && kind(t) != Token::Nameplate)
        .count();
    let dash = if words_before + 1 < WORDS { "-" } else { "" };
    let words = completions(token)
        .iter()
        .map(|word| (format!("{word}{dash}"), (*word).to_string()))
        .collect();
    (start, words)
}

/// The rest of the only word (or nearby nameplate) the token at the end of
/// `line` can become.
#[must_use]
pub fn hint(line: &str, pos: usize, nearby: &Nearby) -> Option<String> {
    if pos != line.len() {
        return None;
    }
    let (start, token) = current(line, pos);
    if start == 0 && !token.is_empty() && kind(token) == Token::Nameplate {
        let mut found = nearby
            .keys()
            .map(ToString::to_string)
            .filter(|nameplate| nameplate.starts_with(token));
        return match (found.next(), found.next()) {
            (Some(only), None) => only.get(token.len()..).map(str::to_string),
            _ => None,
        };
    }
    match completions(token) {
        [word] if !token.is_empty() && kind(token) == Token::Word => {
            word.get(token.len()..).map(str::to_string)
        }
        _ => None,
    }
}

/// Why `line` isn't a target's code, if it isn't.
#[must_use]
pub fn invalid(line: &str) -> Option<String> {
    match Code::parse(line) {
        Ok(code) if code.nameplate().is_some() => None,
        Ok(_) => Some(NAMEPLATE_NEEDED.into()),
        Err(e) => Some(e.to_string()),
    }
}

/// The editor's helper for a code.
struct CodeHelper {
    colors: bool,
    nearby: Arc<Mutex<Nearby>>,
}

impl CodeHelper {
    fn nearby(&self) -> Nearby {
        self.nearby.lock().map_or_default(|n| n.clone())
    }
}

impl Completer for CodeHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let (start, found) = complete(line, pos, &self.nearby());
        let pairs = found
            .into_iter()
            .map(|(replacement, display)| Pair {
                display,
                replacement,
            })
            .collect();
        Ok((start, pairs))
    }
}

impl Hinter for CodeHelper {
    type Hint = String;

    fn hint(&self, line: &str, pos: usize, _: &Context<'_>) -> Option<String> {
        hint(line, pos, &self.nearby())
    }
}

impl Highlighter for CodeHelper {
    fn highlight<'l>(&self, line: &'l str, _pos: usize) -> Cow<'l, str> {
        if !self.colors {
            return Cow::Borrowed(line);
        }
        // Tokens no word starts with, in red: a typo shows at once.
        let mut out = String::with_capacity(line.len());
        let mut token = String::new();
        let flush = |token: &mut String, out: &mut String| {
            if !token.is_empty() && kind(token) == Token::Unknown {
                out.push_str("\x1b[31m");
                out.push_str(token);
                out.push_str("\x1b[0m");
            } else {
                out.push_str(token);
            }
            token.clear();
        };
        for c in line.chars() {
            if is_separator(c) {
                flush(&mut token, &mut out);
                out.push(c);
            } else {
                token.push(c);
            }
        }
        flush(&mut token, &mut out);
        Cow::Owned(out)
    }

    fn highlight_hint<'h>(&self, hint: &'h str) -> Cow<'h, str> {
        if self.colors {
            Cow::Owned(format!("\x1b[2m{hint}\x1b[0m"))
        } else {
            Cow::Borrowed(hint)
        }
    }

    fn highlight_char(&self, _line: &str, _pos: usize, _kind: CmdKind) -> bool {
        self.colors
    }
}

impl Validator for CodeHelper {
    fn validate(&self, ctx: &mut ValidationContext<'_>) -> rustyline::Result<ValidationResult> {
        Ok(match invalid(ctx.input()) {
            Some(reason) => ValidationResult::Invalid(Some(format!("  ({reason})"))),
            None => ValidationResult::Valid(None),
        })
    }
}

impl rustyline::Helper for CodeHelper {}

/// If shutdown cancels the prompt, readline may still be asleep in read(2).
/// Restore the same terminal `PreferTerm` uses before giving it back to the UI.
struct RestoreOnCancel {
    tty: File,
    saved: Option<Termios>,
}

impl RestoreOnCancel {
    fn save() -> Result<Self> {
        let tty = File::options()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .or_else(|_| rustix::io::dup(std::io::stdin()).map(File::from))
            .context("opening the terminal for the code prompt")?;
        let saved = termios::tcgetattr(&tty).context("saving terminal settings")?;
        Ok(Self {
            tty,
            saved: Some(saved),
        })
    }
}

impl Drop for RestoreOnCancel {
    fn drop(&mut self) {
        let Some(saved) = &self.saved else { return };
        let _ = termios::tcsetattr(&self.tty, OptionalActions::Now, saved);
        // Undo readline's bracketed paste mode too.
        let _ = rustix::io::write(&self.tty, b"\x1b[?2004l\r\n");
    }
}

/// Asks for the code shown on the target, on the terminal. Nameplates
/// complete from the targets `nearby`, as they are found meanwhile.
///
/// # Errors
///
/// Without a terminal, or if the operator gives up (Ctrl-C, Ctrl-D).
pub async fn ask_target_code(nearby: Arc<Mutex<Nearby>>) -> Result<Code> {
    const PROMPT: &str = "Code shown on the target: ";
    if !super::interactive() {
        bail!("--code is needed when not running on a terminal");
    }
    let config = Config::builder()
        .auto_add_history(false)
        .completion_type(CompletionType::List)
        // The terminal itself: stdout may be a file for the result.
        .behavior(Behavior::PreferTerm)
        .build();
    let mut editor = Editor::<CodeHelper, DefaultHistory>::with_config(config)
        .context("starting the code prompt")?;
    // With an external printer rustyline polls its SIGINT pipe alongside
    // the tty, even if a different thread received the signal. Without a
    // usable editing terminal, prefer the console's cancellable line input.
    let Ok(_printer) = editor.create_external_printer() else {
        loop {
            let line = super::ask(PROMPT).await.context("no code given")?;
            if let Some(reason) = invalid(&line) {
                super::note(&[reason]);
            } else {
                return Ok(Code::parse(&line)?);
            }
        }
    };
    editor.set_helper(Some(CodeHelper {
        colors: super::colors(),
        nearby,
    }));
    let _terminal = super::suspend();
    let mut restore = RestoreOnCancel::save()?;
    // This is the command's only code prompt. If the command is cancelled,
    // the process must be able to exit without waiting for another key.
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("code prompt".into())
        .spawn(move || {
            if !send.is_closed() {
                let _ = send.send(editor.readline(PROMPT));
            }
        })
        .context("starting the code prompt thread")?;
    let answer = receive.await.context("the code prompt stopped")?;
    // Readline returned and restored the terminal itself.
    restore.saved = None;
    match answer {
        Ok(line) => Ok(Code::parse(&line)?),
        Err(ReadlineError::Interrupted | ReadlineError::Signal(Signal::Interrupt)) => {
            crate::exit::interrupted();
            bail!("interrupted")
        }
        Err(ReadlineError::Eof) => bail!("no code given"),
        Err(e) => Err(e).context("reading the code"),
    }
}
