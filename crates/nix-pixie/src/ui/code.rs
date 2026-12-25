//! Typing a pairing code on the controller's terminal. Words complete with
//! Tab and are checked as they are typed, and an invalid code is refused on
//! Enter without losing what was typed. Unlike `--code`, the code never
//! shows up in the shell's history or the process list.
//!
//! Completion only uses public things: the wordlist, and the nameplates of
//! targets nearby, which they announce anyway. It reveals nothing about the
//! code. Nothing typed is kept: there is no history.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::{Tone, paint, prompt};
use anyhow::{Context as _, Result, bail};
use nix_pixie_proto::code::{Code, WORDS, completions};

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
    let start = before
        .rmatch_indices(is_separator)
        .next()
        .map_or(0, |(i, sep)| i + sep.len());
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

/// Mark tokens that cannot become a code word as the operator types.
pub(super) fn highlight(line: &str) -> String {
    let mut out = String::new();
    for part in line.split_inclusive(is_separator) {
        let token = part.trim_end_matches(is_separator);
        if kind(token) == Token::Unknown {
            out.push_str(&paint(token, Tone::Bad));
            out.push_str(part.strip_prefix(token).unwrap_or_default());
        } else {
            out.push_str(part);
        }
    }
    out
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
    let line = prompt::pairing(PROMPT, &nearby)
        .await
        .context("reading the code")?;
    Ok(Code::parse(&line)?)
}
