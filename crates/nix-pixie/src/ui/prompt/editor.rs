//! Key handling for an inline prompt. Keep ISIG and output processing: the
//! usual controller shutdown path handles Ctrl-C, and logs still use LF.

use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::termios::{self, LocalModes, OptionalActions, SpecialCodeIndex, Termios};
use zeroize::Zeroizing;

use super::{Kind, Question, code};

pub(super) fn enter() -> Result<Termios> {
    let stdin = std::io::stdin();
    let saved = termios::tcgetattr(&stdin).context("saving terminal settings")?;
    let mut mode = saved.clone();
    mode.local_modes
        .remove(LocalModes::ECHO | LocalModes::ECHONL | LocalModes::ICANON | LocalModes::IEXTEN);
    mode.special_codes[SpecialCodeIndex::VMIN] = 0;
    mode.special_codes[SpecialCodeIndex::VTIME] = 0;
    termios::tcsetattr(&stdin, OptionalActions::Now, &mode).context("disabling terminal echo")?;
    Ok(saved)
}

/// The cursor is always a byte offset at a character boundary. A secret
/// stays here, never in the console, its input queue or an event.
#[derive(Default)]
pub(super) struct Editor {
    pub line: Zeroizing<String>,
    pub cursor: usize,
    escape: Option<String>,
    utf8: Zeroizing<Vec<u8>>,
}

/// What needs to happen before the next key.
enum Action {
    Edit,
    Message(String),
    Submit,
    End,
}

impl Editor {
    fn left(&self) -> usize {
        self.line.floor_char_boundary(self.cursor.saturating_sub(1))
    }

    fn right(&self) -> usize {
        self.line.ceil_char_boundary(self.cursor + 1)
    }

    fn delete(&mut self) {
        let right = self.right();
        self.line.drain(self.cursor..right);
    }

    fn escape(&mut self, byte: u8) {
        let Some(seq) = &mut self.escape else { return };
        seq.push(char::from(byte));
        if matches!(seq.as_str(), "[" | "O") || (seq.len() < 16 && !(0x40..=0x7e).contains(&byte)) {
            return;
        }
        match seq.as_str() {
            "[D" | "OD" => self.cursor = self.left(),
            "[C" | "OC" => self.cursor = self.right(),
            "[H" | "OH" | "[1~" => self.cursor = 0,
            "[F" | "OF" | "[4~" => self.cursor = self.line.len(),
            "[3~" => self.delete(),
            _ => {}
        }
        self.escape = None;
    }

    fn complete(&mut self, nearby: &code::Nearby) -> Action {
        let (start, found) = code::complete(&self.line, self.cursor, nearby);
        match found.as_slice() {
            [] => Action::Edit,
            [(word, _)] => {
                self.line.replace_range(start..self.cursor, word);
                self.cursor = start + word.len();
                Action::Edit
            }
            _ => Action::Message(
                found
                    .into_iter()
                    .map(|(_, label)| label)
                    .collect::<Vec<_>>()
                    .join("  "),
            ),
        }
    }

    fn key(&mut self, byte: u8, kind: Kind<'_>) -> Result<Action> {
        if self.escape.is_some() && byte >= 0x20 {
            self.escape(byte);
            return Ok(Action::Edit);
        }
        self.escape = None;
        match byte {
            b'\r' | b'\n' => {
                if matches!(kind, Kind::Code(_))
                    && let Some(reason) = code::invalid(&self.line)
                {
                    return Ok(Action::Message(reason));
                }
                return Ok(Action::Submit);
            }
            b'\t' => {
                if let Kind::Code(nearby) = kind
                    && let Ok(nearby) = nearby.lock()
                {
                    return Ok(self.complete(&nearby));
                }
            }
            0x1b => self.escape = Some(String::new()),
            0x01 => self.cursor = 0, // Ctrl-A
            0x02 => self.cursor = self.left(),
            0x03 => {
                crate::exit::interrupted();
                bail!("interrupted");
            }
            0x04 if self.line.is_empty() => return Ok(Action::End),
            0x04 => self.delete(),
            0x05 => self.cursor = self.line.len(),
            0x06 => self.cursor = self.right(),
            0x08 | 0x7f => {
                let left = self.left();
                self.line.drain(left..self.cursor);
                self.cursor = left;
            }
            0x0b => self.line.truncate(self.cursor), // Ctrl-K
            0x15 => {
                // Ctrl-U
                self.line.drain(..self.cursor);
                self.cursor = 0;
            }
            0x17 => {
                // Ctrl-W
                let left = self
                    .line
                    .get(..self.cursor)
                    .unwrap_or_default()
                    .trim_end()
                    .rfind(char::is_whitespace)
                    .map_or(0, |i| self.line.ceil_char_boundary(i + 1));
                self.line.drain(left..self.cursor);
                self.cursor = left;
            }
            0x20.. => {
                self.utf8.push(byte);
                match std::str::from_utf8(&self.utf8) {
                    Ok(text) => {
                        if !text.contains(char::is_control) {
                            self.line.insert_str(self.cursor, text);
                            self.cursor += text.len();
                        }
                        self.utf8.clear();
                    }
                    Err(e) if e.error_len().is_none() => {}
                    Err(_) => bail!("terminal input is not UTF-8"),
                }
            }
            _ => {}
        }
        ensure!(self.line.len() <= 65536, "answer exceeds 64 KiB");
        Ok(Action::Edit)
    }
}

/// Poll in the asking future, not a blocking task that could outlive it.
/// Read only through Enter: two passphrases may already be waiting on a PTY.
pub(super) async fn read(
    prompt: &mut Question,
    kind: Kind<'_>,
) -> Result<Option<Zeroizing<String>>> {
    let mut editor = Editor::default();
    let stdin = std::io::stdin();
    let mut timer = tokio::time::interval(Duration::from_millis(16));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut byte = Zeroizing::new([0u8]);
    loop {
        timer.tick().await;
        let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
        match poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            }),
        ) {
            Ok(0) | Err(Errno::INTR) => continue,
            result => {
                result.context("polling the terminal")?;
            }
        }
        if fds
            .first()
            .is_some_and(|fd| fd.revents().intersects(PollFlags::HUP | PollFlags::ERR))
        {
            return Ok(None);
        }
        // Coalesce a paste into a single redraw, yielding between batches.
        for _ in 0..512 {
            match rustix::io::read(&stdin, &mut byte[..]) {
                Ok(0) | Err(Errno::INTR | Errno::AGAIN) => break,
                Err(e) => return Err(e).context("reading from the terminal"),
                Ok(_) => {}
            }
            let [key] = *byte;
            match editor.key(key, kind)? {
                Action::Edit => {}
                Action::Message(text) => prompt.refresh(&editor, kind, Some(&text)),
                Action::Submit => return Ok(Some(editor.line)),
                Action::End => return Ok(None),
            }
        }
        prompt.refresh(&editor, kind, None);
    }
}
