//! A question and the visible part of its answer are one console frame.
//! Only the asking future owns the editor and terminal mode; cancelling it
//! ends the question and restores the terminal without waiting for a key.

mod editor;

use std::fs::File;
use std::io::{IsTerminal, Write};
use std::sync::Mutex;

use anyhow::{Context, Result, ensure};
use rustix::termios::{self, OptionalActions, Termios};
use unicode_width::UnicodeWidthChar;
use zeroize::Zeroizing;

use super::code::{self, Nearby};
use super::{Tone, console, render, write};
use editor::Editor;

/// The renderer never sees passphrase bytes, not even their count.
#[derive(Default)]
pub(super) struct Display {
    pub question: String,
    /// The panel was too tall and has been committed to scrollback.
    pub standalone: bool,
    /// A prompt on the input terminal while stderr goes elsewhere.
    pub separate: bool,
    text: String,
    cursor: usize,
    code: bool,
    hint: String,
}

pub(super) fn columns(width: usize) -> usize {
    if width == 0 { 79 } else { width - 1 }
}

impl Display {
    /// Scroll the answer horizontally, not the question or its panel. Return
    /// how far to move the cursor back over the suffix and completion hint.
    pub fn append(&self, rows: &mut [String], columns: usize, colors: bool) -> usize {
        let Some(row) = rows.last_mut() else { return 0 };
        let room = columns.saturating_sub(render::width(row));
        let before = self.text.get(..self.cursor).unwrap_or_default();
        let mut start = self.cursor;
        let mut used = 0;
        let suffix = self.text.get(self.cursor..).unwrap_or_default();
        let prefix_room = room.saturating_sub(render::width(suffix).min(room / 3));
        for (i, c) in before.char_indices().rev() {
            let width = c.width().unwrap_or(0);
            if used + width > prefix_room {
                break;
            }
            used += width;
            start = i;
        }
        let visible = self.text.get(start..).unwrap_or_default();
        let shown = if self.code && colors {
            code::highlight(visible)
        } else {
            visible.into()
        };
        let shown = render::truncate(&shown, room);
        let width = render::width(&shown);
        row.push_str(&shown);
        let hint = if colors && render::width(&self.hint) <= room.saturating_sub(width) {
            row.push_str(&render::paint(&self.hint, Tone::Dim, true));
            render::width(&self.hint)
        } else {
            0
        };
        (width + hint).saturating_sub(used)
    }
}

/// Plain input keeps the terminal's own line discipline. A live question
/// instead takes over echo and editing. Secrets always disable echo.
#[derive(Clone, Copy)]
enum Kind<'a> {
    Answer,
    Code(&'a Mutex<Nearby>),
    Secret,
}

/// Owns the current question until its answer is committed (or cancelled).
struct Question {
    saved: Option<Termios>,
    /// The code and passphrase are still asked on the operator's terminal
    /// when stderr is a log file. Never copy either into that file.
    separate: Option<File>,
    drawn: usize,
    echoed: bool,
    record: Option<String>,
}

impl Question {
    fn begin(question: &str, kind: Kind<'_>) -> Result<Self> {
        let console = console();
        let mut s = console.lock();
        ensure!(
            s.prompt.is_none() && s.suspended == 0,
            "terminal already in use"
        );
        let separate = if !matches!(kind, Kind::Answer) && !std::io::stderr().is_terminal() {
            Some(
                File::options()
                    .write(true)
                    .open("/proc/self/fd/0")
                    .context("opening the input terminal for the prompt")?,
            )
        } else {
            None
        };
        let edit = s.input.tty
            && (console.live()
                || matches!(kind, Kind::Secret)
                || (separate.is_some()
                    && std::env::var("TERM").is_ok_and(|t| !t.is_empty() && t != "dumb")));
        if !matches!(kind, Kind::Secret) {
            s.input.drop_typeahead();
        }
        let saved = edit.then(editor::enter).transpose()?;
        let mut this = Self {
            saved,
            separate,
            drawn: 0,
            echoed: s.input.tty && !edit,
            record: None,
        };
        let display = Display {
            question: question.into(),
            code: matches!(kind, Kind::Code(_)),
            separate: this.separate.is_some(),
            ..Display::default()
        };
        if let Some(tty) = &mut this.separate {
            if edit && display.code {
                this.draw_separate(&display, None);
            } else {
                let _ = tty.write_all(question.as_bytes());
            }
        } else if !console.live() {
            write(question);
        }
        s.prompt = Some(display);
        console.redraw(&mut s);
        Ok(this)
    }

    fn draw_separate(&mut self, display: &Display, message: Option<&str>) {
        let Some(tty) = &mut self.separate else {
            return;
        };
        let width = termios::tcgetwinsize(&*tty).map_or(0, |w| usize::from(w.ws_col));
        let columns = columns(width);
        let mut rows = render::prompt_rows(&display.question, columns, false);
        let left = display.append(&mut rows, columns, false);
        let mut out = String::from(super::SYNC_BEGIN);
        super::to_top(self.drawn, &mut out);
        if let Some(text) = message {
            out.push_str("\x1b[J");
            out.push_str(&super::with_newline(text));
        }
        super::push_lines(&mut out, &rows, left);
        out.push_str(super::SYNC_END);
        self.drawn = rows.len();
        let _ = tty.write_all(out.as_bytes());
    }

    fn refresh(&mut self, editor: &Editor, kind: Kind<'_>, message: Option<&str>) {
        if matches!(kind, Kind::Secret) {
            return;
        }
        let console = console();
        let mut s = console.lock();
        let Some(display) = &mut s.prompt else { return };
        display.text.clone_from(&editor.line);
        display.cursor = editor.cursor;
        if let Kind::Code(nearby) = kind {
            display.hint = nearby
                .lock()
                .ok()
                .and_then(|n| code::hint(&editor.line, editor.cursor, &n))
                .unwrap_or_default();
        }
        if display.separate {
            self.draw_separate(display, message);
        } else if let Some(text) = message {
            console.print_above(&mut s, text);
        } else {
            console.redraw(&mut s);
        }
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        let console = console();
        let mut s = console.lock();
        if let Some(saved) = &self.saved {
            let _ = termios::tcsetattr(std::io::stdin(), OptionalActions::Now, saved);
        }
        let Some(display) = s.prompt.take() else {
            return;
        };
        if let Some(tty) = &mut self.separate {
            if !self.echoed || self.record.is_none() {
                let _ = writeln!(tty);
            }
        } else if console.live() {
            let mut lines = std::mem::take(&mut s.panel);
            let question = super::paint(&display.question, Tone::Bold);
            lines.push(format!(
                "{question}{}",
                self.record.as_deref().unwrap_or_default()
            ));
            console.print_above(&mut s, &lines.join("\n"));
        } else if !self.echoed || self.record.is_none() {
            write(&format!("{}\n", self.record.as_deref().unwrap_or_default()));
        }
        s.pending.flush();
    }
}

async fn read(question: &str, kind: Kind<'_>) -> Result<Option<Zeroizing<String>>> {
    let mut prompt = Question::begin(question, kind)?;
    let answer = if prompt.saved.is_some() {
        editor::read(&mut prompt, kind).await?
    } else {
        super::line().await.map(Zeroizing::new)
    };
    if !matches!(kind, Kind::Secret) {
        prompt.record = answer.as_ref().map(|line| line.to_string());
    }
    Ok(answer)
}

pub(super) async fn ask(question: &str) -> Result<Option<String>> {
    Ok(read(question, Kind::Answer)
        .await?
        .map(|mut line| std::mem::take(&mut *line)))
}

pub(super) async fn pairing(question: &str, nearby: &Mutex<Nearby>) -> Result<Zeroizing<String>> {
    loop {
        let line = read(question, Kind::Code(nearby))
            .await?
            .context("no code given")?;
        // On a dumb terminal the kernel edits the line, so a typo needs a
        // fresh prompt. The live editor refuses Enter without losing it.
        if let Some(reason) = code::invalid(&line) {
            super::note(&[reason]);
        } else {
            return Ok(line);
        }
    }
}

pub(crate) async fn passphrase(question: &str) -> Result<Zeroizing<String>> {
    ensure!(super::interactive(), "a passphrase needs a terminal");
    read(question, Kind::Secret)
        .await?
        .context("no passphrase given")
}
