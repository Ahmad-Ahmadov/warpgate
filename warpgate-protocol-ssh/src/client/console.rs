//! The restricted shell: what someone who may not have a full one is given instead.
//!
//! A line editor and nothing more. It shows the prompt, edits, remembers and completes
//! lines, and hands each one out to be checked and run on its own.
//! `SessionChannel::run_console` does the checking and the running: nothing typed here
//! reaches a shell on the target as typed.

use std::collections::VecDeque;
use std::fmt::Write as _;

use warpgate_common::{CommandLine, parse_command_line, pattern_stem};
use warpgate_core::control_policy::ConsoleGuide;

/// The longest line taken. A longer one is refused whole, never cut.
const MAX_LINE: usize = 4096;
/// What may be typed or piped in and still be waiting to be taken.
const MAX_PENDING: usize = 64 * 1024;
/// How much input is taken before what it gave has to be sent: a few keys can draw many
/// bytes, and only what is being sent is held back for a client that is not reading.
const STEP: usize = 64;
/// The longest directory shown in the prompt. Of a longer one, the end is shown.
const MAX_SHOWN_DIRECTORY: usize = 48;
/// How many lines the arrow keys bring back.
const MAX_HISTORY: usize = 100;
/// The longest key sequence read.
const MAX_SEQUENCE: usize = 16;
/// The most completions listed at once.
const MAX_LISTED: usize = 30;

const CLEAR_SCREEN: &[u8] = b"\x1b[H\x1b[2J";

const BANNER: &[u8] =
    b"Restricted shell: Warpgate checks each line before it runs. Type `help` for more.\r\n";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// Bytes for the client's terminal.
    Show(Vec<u8>),
    /// A message of the console's own, on a line of its own.
    Say(String),
    /// A line to check and run. Answer with [`Console::finished`].
    Run(String),
    /// The lines of `help`, to be said. Answer with [`Console::finished`] too, so that
    /// asking again and again waits for the client to take them.
    Help(Vec<String>),
    /// Stop the command that is running.
    Interrupt,
    /// End the console with this exit status.
    Exit(u32),
}

/// Inside what a cursor or function key sends.
#[derive(Default)]
enum Escape {
    #[default]
    None,
    Started,
    /// What has been read of the key so far.
    Sequence(Vec<u8>),
}

/// A byte of a UTF-8 character other than its first.
const fn continues(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

/// The columns text takes, one for each character. Wide characters are not told apart,
/// which misplaces the cursor while a line with them is being edited, and nothing else.
fn width(text: &[u8]) -> usize {
    text.iter().filter(|&&byte| !continues(byte)).count()
}

fn common_prefix<'a>(a: &'a str, b: &str) -> &'a str {
    let end = a
        .char_indices()
        .zip(b.chars())
        .find(|&((_, x), y)| x != y)
        .map_or_else(|| a.len().min(b.len()), |((at, _), _)| at);
    a.get(..end).unwrap_or(a)
}

fn section(lines: &mut Vec<String>, title: &str, entries: &[String]) {
    if !entries.is_empty() {
        lines.push(title.to_owned());
        lines.extend(entries.iter().map(|entry| format!("  {entry}")));
    }
}

/// A directory as the prompt shows it.
fn shortened(directory: &str) -> String {
    let length = directory.chars().count();
    if length <= MAX_SHOWN_DIRECTORY {
        return directory.to_owned();
    }
    let end = directory
        .chars()
        .skip(length + 3 - MAX_SHOWN_DIRECTORY)
        .collect::<String>();
    format!("...{end}")
}

/// What `help` says.
fn help_lines(guide: &ConsoleGuide) -> Vec<String> {
    let mut lines = vec![
        "Warpgate reads each line, checks it and runs it on its own: a command gets no input,"
            .to_owned(),
        "and variables do not carry over.".to_owned(),
        "Arrows edit and recall lines, Tab completes, Ctrl-C stops a command, `exit` leaves."
            .to_owned(),
    ];
    if guide.any_command {
        lines.push("Any command may be run, except what a policy denies.".to_owned());
    } else {
        section(&mut lines, "Allowed commands:", &guide.commands);
        section(
            &mut lines,
            "Allowed patterns (`*` is one value, `**` anything):",
            &guide.patterns,
        );
    }
    let joins = [(guide.pipes, "|"), (guide.sequences, "; && ||")]
        .into_iter()
        .filter_map(|(on, operators)| on.then_some(operators))
        .collect::<Vec<_>>();
    if !joins.is_empty() {
        lines.push(format!("Commands may be joined with {}", joins.join(" ")));
    }
    if guide.sudo {
        lines.push("An allowed command may be run as `sudo -n <command>`.".to_owned());
    }
    if guide.several_policies {
        lines.push("More than one policy covers you, and each has to allow a command.".to_owned());
    }
    if guide.directories.is_empty() {
        lines.push("Every command starts in the home directory.".to_owned());
    } else {
        section(
            &mut lines,
            "`cd`, on a line of its own, may move to these and what is under them:",
            &guide.directories,
        );
    }
    lines
}

/// What Tab completes a line from.
fn completions(guide: &ConsoleGuide) -> Vec<String> {
    let change_to = |directory: &String| {
        let line = CommandLine {
            commands: vec![vec!["cd".to_owned(), directory.clone()]],
            operators: vec![],
        }
        .render();
        // Only what can be typed.
        parse_command_line(&line).is_ok().then_some(line)
    };
    let mut all = guide.commands.clone();
    all.extend(guide.patterns.iter().filter_map(|p| pattern_stem(p)));
    all.extend(guide.directories.iter().filter_map(change_to));
    all.extend(["exit".to_owned(), "help".to_owned()]);
    all.sort();
    all.dedup();
    all
}

pub(super) struct Console {
    /// The client has a terminal: echo, editing and a prompt.
    terminal: bool,
    /// The width of that terminal.
    columns: usize,
    connected_to: String,
    prompt: String,
    line: Vec<u8>,
    /// Where in the line the next character goes, as a byte index.
    cursor: usize,
    /// How far the terminal's cursor is from the start of the prompt, in columns.
    drawn: usize,
    /// The terminal no longer shows the line as it is. It is drawn again once all that was
    /// sent has been taken, so a paste does not redraw it for every character.
    stale: bool,
    /// Completions were already listed for what is being taken.
    listed: bool,
    too_long: bool,
    escape: Escape,
    after_cr: bool,
    /// A command is running.
    busy: bool,
    pending: VecDeque<u8>,
    eof: bool,
    done: bool,
    /// The exit status of the last command.
    status: u32,
    /// Earlier lines, oldest first. Kept only as long as the channel is, and never logged.
    history: VecDeque<Vec<u8>>,
    /// Which of them is being shown.
    recalled: Option<usize>,
    /// What was typed before one was shown in its place.
    draft: Vec<u8>,
    help: Vec<String>,
    completions: Vec<String>,
}

impl Console {
    pub fn new(connected_to: &str, terminal: bool) -> Self {
        Self {
            terminal,
            columns: 80,
            connected_to: connected_to.to_owned(),
            prompt: format!("{connected_to}> "),
            line: Vec::new(),
            cursor: 0,
            drawn: 0,
            stale: false,
            listed: false,
            too_long: false,
            escape: Escape::None,
            after_cr: false,
            busy: false,
            pending: VecDeque::new(),
            eof: false,
            done: false,
            status: 0,
            history: VecDeque::new(),
            recalled: None,
            draft: Vec::new(),
            help: help_lines(&ConsoleGuide::default()),
            completions: completions(&ConsoleGuide::default()),
        }
    }

    /// With what `help` lists and Tab completes from.
    pub fn with_guide(mut self, guide: &ConsoleGuide) -> Self {
        self.help = help_lines(guide);
        self.completions = completions(guide);
        self
    }

    /// The client's terminal is this wide.
    pub fn resize(&mut self, columns: u16) {
        self.columns = usize::from(columns).max(2);
    }

    /// The directory commands now start in, for the prompt. `None` is the home directory.
    pub fn set_directory(&mut self, directory: Option<&str>) {
        let connected_to = &self.connected_to;
        self.prompt = match directory {
            Some(directory) => format!("{connected_to}:{}> ", shortened(directory)),
            None => format!("{connected_to}> "),
        };
    }

    pub fn start(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        self.show(BANNER, &mut actions);
        self.show_prompt(&mut actions);
        actions
    }

    /// What the client sent. Only the first [`STEP`] bytes are taken at once: see
    /// [`Console::has_more`].
    pub fn input(&mut self, data: &[u8]) -> Vec<Action> {
        let mut actions = Vec::new();
        self.listed = false;
        let mut taken = 0;
        for &byte in data {
            if self.done {
                break;
            }
            if self.busy && self.terminal && byte == 0x03 {
                // Only a terminal has an interrupt key: piped input is all text.
                self.pending.clear();
                actions.push(Action::Interrupt);
            } else if !self.busy && self.pending.is_empty() && taken < STEP {
                taken += 1;
                self.take(byte, &mut actions);
            } else if self.pending.len() < MAX_PENDING {
                self.pending.push_back(byte);
            } else {
                actions.push(Action::Say("too much input is waiting".into()));
                self.exit(1, &mut actions);
            }
        }
        self.flush(&mut actions);
        actions
    }

    /// Input is waiting that can be taken now. Once what the last call gave has been
    /// sent, [`Console::resume`] takes the next of it.
    pub const fn has_more(&self) -> bool {
        !self.busy && !self.done && !self.pending.is_empty()
    }

    /// Takes the next of what is waiting.
    pub fn resume(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        self.listed = false;
        self.take_waiting(&mut actions);
        self.flush(&mut actions);
        actions
    }

    /// The command handed out has ended.
    pub fn finished(&mut self, status: u32) -> Vec<Action> {
        let mut actions = Vec::new();
        self.busy = false;
        self.listed = false;
        self.status = status;
        self.show_prompt(&mut actions);
        self.take_waiting(&mut actions);
        self.flush(&mut actions);
        actions
    }

    /// The client will send no more.
    pub fn eof(&mut self) -> Vec<Action> {
        self.eof = true;
        let mut actions = Vec::new();
        if self.pending.is_empty() {
            self.end_of_input(&mut actions);
        }
        actions
    }

    fn take_waiting(&mut self, actions: &mut Vec<Action>) {
        for _ in 0..STEP {
            if self.busy || self.done {
                break;
            }
            let Some(byte) = self.pending.pop_front() else {
                break;
            };
            self.take(byte, actions);
        }
        if self.eof && self.pending.is_empty() {
            self.end_of_input(actions);
        }
    }

    /// With no more input coming, runs what is left and then leaves.
    fn end_of_input(&mut self, actions: &mut Vec<Action>) {
        if !self.busy && !self.done && (!self.line.is_empty() || self.too_long) {
            self.leave_line(actions);
            self.submit(actions);
        }
        if !self.busy && !self.done {
            self.exit(self.status, actions);
        }
    }

    fn take(&mut self, byte: u8, actions: &mut Vec<Action>) {
        let after_cr = std::mem::replace(&mut self.after_cr, byte == b'\r');
        if byte == b'\n' && after_cr {
            return;
        }
        if byte == b'\r' || byte == b'\n' {
            self.escape = Escape::None;
            self.leave_line(actions);
            self.submit(actions);
            return;
        }
        if !self.terminal {
            self.append(byte);
            return;
        }
        match std::mem::take(&mut self.escape) {
            Escape::Started => {
                if byte == b'[' || byte == b'O' {
                    self.escape = Escape::Sequence(Vec::new());
                }
                return;
            }
            Escape::Sequence(mut read) => {
                if (0x40..=0x7e).contains(&byte) {
                    self.key(&read, byte, actions);
                } else {
                    if read.len() < MAX_SEQUENCE {
                        read.push(byte);
                    }
                    self.escape = Escape::Sequence(read);
                }
                return;
            }
            Escape::None => {}
        }
        match byte {
            0x1b => self.escape = Escape::Started,
            // Ctrl-A, Ctrl-E
            0x01 => self.move_cursor(0, actions),
            0x05 => self.move_cursor(self.line.len(), actions),
            // Ctrl-B, Ctrl-F
            0x02 => self.move_cursor(self.before(self.cursor), actions),
            0x06 => self.move_cursor(self.after(self.cursor), actions),
            // Ctrl-C
            0x03 => self.abandon(actions),
            // Ctrl-D: leaves from an empty line, deletes otherwise.
            0x04 => {
                if self.line.is_empty() && !self.too_long {
                    self.flush(actions);
                    self.show(b"\r\n", actions);
                    self.exit(self.status, actions);
                } else {
                    self.remove(self.cursor, self.after(self.cursor));
                }
            }
            0x08 | 0x7f => self.remove(self.before(self.cursor), self.cursor),
            b'\t' => self.complete(actions),
            // Ctrl-K, Ctrl-U, Ctrl-W
            0x0b => self.remove(self.cursor, self.line.len()),
            0x15 => self.remove(0, self.cursor),
            0x17 => self.remove(self.word_before(self.cursor), self.cursor),
            // Ctrl-L
            0x0c => {
                self.show(CLEAR_SCREEN, actions);
                self.drawn = 0;
                self.stale = true;
            }
            // Ctrl-P, Ctrl-N
            0x10 => self.history_back(),
            0x0e => self.history_forward(),
            0x00..=0x1f => {}
            _ => self.insert(byte, actions),
        }
    }

    /// A key that sends `ESC [ params last` or `ESC O last`. One with a modifier held is
    /// taken as the key alone; one not known does nothing.
    fn key(&mut self, params: &[u8], last: u8, actions: &mut Vec<Action>) {
        let first = params.split(|&b| b == b';').next().unwrap_or_default();
        match (last, first) {
            (b'A', _) => self.history_back(),
            (b'B', _) => self.history_forward(),
            (b'C', _) => self.move_cursor(self.after(self.cursor), actions),
            (b'D', _) => self.move_cursor(self.before(self.cursor), actions),
            (b'H', _) | (b'~', b"1" | b"7") => self.move_cursor(0, actions),
            (b'F', _) | (b'~', b"4" | b"8") => self.move_cursor(self.line.len(), actions),
            (b'~', b"3") => self.remove(self.cursor, self.after(self.cursor)),
            _ => {}
        }
    }

    /// Where the character before `at` starts.
    fn before(&self, at: usize) -> usize {
        let mut at = at.saturating_sub(1);
        while at > 0 && self.line.get(at).copied().is_some_and(continues) {
            at -= 1;
        }
        at
    }

    /// Where the character after the one at `at` starts.
    fn after(&self, at: usize) -> usize {
        let mut at = (at + 1).min(self.line.len());
        while self.line.get(at).copied().is_some_and(continues) {
            at += 1;
        }
        at
    }

    /// Where the word ending at `at` starts.
    fn word_before(&self, at: usize) -> usize {
        let typed = self.line.get(..at).unwrap_or_default();
        let end = typed.iter().rposition(|&b| b != b' ').map_or(0, |i| i + 1);
        let word = typed.get(..end).unwrap_or_default();
        word.iter().rposition(|&b| b == b' ').map_or(0, |i| i + 1)
    }

    /// Adds to the end of the line. `false` when it is already as long as it may be.
    fn append(&mut self, byte: u8) -> bool {
        self.too_long |= self.line.len() >= MAX_LINE;
        if !self.too_long {
            self.line.push(byte);
            self.cursor = self.line.len();
        }
        !self.too_long
    }

    /// Types a byte where the cursor is.
    fn insert(&mut self, byte: u8, actions: &mut Vec<Action>) {
        if self.cursor >= self.line.len() {
            if self.append(byte) && !self.stale {
                self.show(&[byte], actions);
                if !continues(byte) {
                    self.drawn += 1;
                }
                if std::str::from_utf8(&self.line).is_ok() {
                    self.wrap(actions);
                }
            }
        } else if self.too_long || self.line.len() >= MAX_LINE {
            self.too_long = true;
        } else {
            self.line.insert(self.cursor, byte);
            self.cursor += 1;
            self.stale = true;
        }
    }

    /// Takes the bytes from `from` to `to` off the line, and leaves the cursor there.
    fn remove(&mut self, from: usize, to: usize) {
        if from >= to || to > self.line.len() {
            return;
        }
        self.line.drain(from..to);
        self.cursor = from;
        // Nothing is left of what was too long.
        if self.line.is_empty() {
            self.too_long = false;
        }
        self.stale = true;
    }

    fn move_cursor(&mut self, to: usize, actions: &mut Vec<Action>) {
        self.cursor = to.min(self.line.len());
        self.put_cursor(actions);
    }

    /// Ctrl-C at the prompt: the line is given up.
    fn abandon(&mut self, actions: &mut Vec<Action>) {
        self.move_cursor(self.line.len(), actions);
        self.flush(actions);
        self.show(b"^C\r\n", actions);
        self.clear_line();
        self.show_prompt(actions);
    }

    fn clear_line(&mut self) {
        self.line.clear();
        self.cursor = 0;
        self.too_long = false;
        self.recalled = None;
        self.draft.clear();
    }

    fn history_back(&mut self) {
        let shown = self.recalled.unwrap_or(self.history.len());
        let Some(earlier) = shown.checked_sub(1) else {
            return;
        };
        if self.recalled.is_none() {
            self.draft = std::mem::take(&mut self.line);
            // A line too long to run is not kept: it would come back cut.
            if self.too_long {
                self.draft.clear();
            }
        }
        self.recall(Some(earlier));
    }

    fn history_forward(&mut self) {
        let Some(at) = self.recalled else {
            return;
        };
        let later = Some(at + 1).filter(|&later| later < self.history.len());
        self.recall(later);
    }

    /// Shows the remembered line `which`, or else what was being typed.
    fn recall(&mut self, which: Option<usize>) {
        self.line = match which.and_then(|at| self.history.get(at)) {
            Some(line) => line.clone(),
            None => std::mem::take(&mut self.draft),
        };
        self.recalled = which;
        self.cursor = self.line.len();
        self.too_long = false;
        self.stale = true;
    }

    /// Tab: as much of the line as all that starts like it shares, or else what there is.
    fn complete(&mut self, actions: &mut Vec<Action>) {
        if self.cursor < self.line.len() {
            return;
        }
        let Ok(typed) = std::str::from_utf8(&self.line) else {
            return;
        };
        let matches = self
            .completions
            .iter()
            .filter(|completion| completion.starts_with(typed))
            .cloned()
            .collect::<Vec<_>>();
        let Some(first) = matches.first() else {
            // Nothing to offer: a space, as pasted text expects.
            if !typed.is_empty() && !typed.ends_with(' ') {
                self.insert(b' ', actions);
            }
            return;
        };
        let shared = matches
            .iter()
            .fold(first.as_str(), |shared, other| common_prefix(shared, other));
        let rest = shared.get(typed.len()..).unwrap_or_default().to_owned();
        if !rest.is_empty() {
            for byte in rest.bytes() {
                self.insert(byte, actions);
            }
        } else if matches.len() > 1 {
            self.list(&matches, actions);
        }
    }

    /// Lists completions under the line, and draws the line again below them.
    fn list(&mut self, matches: &[String], actions: &mut Vec<Action>) {
        // Once for what was sent, however many Tabs it holds.
        if std::mem::replace(&mut self.listed, true) {
            return;
        }
        self.flush(actions);
        self.end_row(actions);
        for entry in matches.iter().take(MAX_LISTED) {
            self.show(entry.as_bytes(), actions);
            self.show(b"\r\n", actions);
        }
        if let Some(more) = matches.len().checked_sub(MAX_LISTED).filter(|&n| n > 0) {
            let note = format!("... and {more} more: type `help`\r\n");
            self.show(note.as_bytes(), actions);
        }
        self.drawn = 0;
        self.stale = true;
    }

    /// Moves the terminal's cursor `to` columns from the start of the prompt.
    fn move_to(&mut self, to: usize, actions: &mut Vec<Action>) {
        let from_row = self.drawn / self.columns;
        let (row, column) = (to / self.columns, to % self.columns);
        let mut out = String::new();
        if row < from_row {
            let _ = write!(out, "\x1b[{}A", from_row - row);
        } else if row > from_row {
            let _ = write!(out, "\x1b[{}B", row - from_row);
        }
        out.push('\r');
        if column > 0 {
            let _ = write!(out, "\x1b[{column}C");
        }
        self.show(out.as_bytes(), actions);
        self.drawn = to;
    }

    /// After the last column is written a terminal's cursor waits there. This puts it on the
    /// next line, where it is counted to be.
    fn wrap(&self, actions: &mut Vec<Action>) {
        if self.drawn > 0 && self.drawn.is_multiple_of(self.columns) {
            self.show(b"\r\n", actions);
        }
    }

    /// Leaves the cursor at the start of the line after what has been drawn.
    fn end_row(&self, actions: &mut Vec<Action>) {
        if self.drawn == 0 || !self.drawn.is_multiple_of(self.columns) {
            self.show(b"\r\n", actions);
        }
    }

    fn put_cursor(&mut self, actions: &mut Vec<Action>) {
        // Drawing the line again puts it there.
        if self.stale {
            return;
        }
        let typed = self.line.get(..self.cursor).unwrap_or(&self.line);
        let to = width(self.prompt.as_bytes()) + width(typed);
        if to != self.drawn {
            self.move_to(to, actions);
        }
    }

    /// Draws the prompt and the line again, if the terminal no longer shows them.
    fn flush(&mut self, actions: &mut Vec<Action>) {
        if !std::mem::take(&mut self.stale) || !self.terminal {
            return;
        }
        self.move_to(0, actions);
        self.show(b"\x1b[J", actions);
        self.show(self.prompt.as_bytes(), actions);
        self.show(&self.line, actions);
        self.drawn = width(self.prompt.as_bytes()) + width(&self.line);
        self.wrap(actions);
        self.put_cursor(actions);
    }

    /// Enter: the cursor goes past the line, so what follows starts below it.
    fn leave_line(&mut self, actions: &mut Vec<Action>) {
        if self.terminal {
            self.move_cursor(self.line.len(), actions);
            self.flush(actions);
            self.end_row(actions);
        }
    }

    fn submit(&mut self, actions: &mut Vec<Action>) {
        let line = std::mem::take(&mut self.line);
        let too_long = self.too_long;
        self.clear_line();
        if too_long {
            return self.refuse("the line is too long to run", actions);
        }
        let Ok(line) = String::from_utf8(line) else {
            return self.refuse("the line is not valid UTF-8", actions);
        };
        let line = line.trim();
        self.remember(line.as_bytes());
        match line {
            "" => self.show_prompt(actions),
            "exit" | "quit" | "logout" => self.exit(self.status, actions),
            "help" => {
                self.busy = true;
                actions.push(Action::Help(self.help.clone()));
            }
            "clear" => {
                self.show(CLEAR_SCREEN, actions);
                self.show_prompt(actions);
            }
            command => {
                self.busy = true;
                actions.push(Action::Run(command.to_owned()));
            }
        }
    }

    fn remember(&mut self, line: &[u8]) {
        let repeated = self.history.back().is_some_and(|last| last == line);
        if !self.terminal || line.is_empty() || repeated {
            return;
        }
        self.history.push_back(line.to_vec());
        if self.history.len() > MAX_HISTORY {
            self.history.pop_front();
        }
    }

    fn refuse(&mut self, why: &str, actions: &mut Vec<Action>) {
        self.status = 126;
        actions.push(Action::Say(why.into()));
        self.show_prompt(actions);
    }

    fn exit(&mut self, status: u32, actions: &mut Vec<Action>) {
        self.done = true;
        actions.push(Action::Exit(status));
    }

    fn show(&self, bytes: &[u8], actions: &mut Vec<Action>) {
        if !self.terminal {
            return;
        }
        match actions.last_mut() {
            Some(Action::Show(shown)) => shown.extend_from_slice(bytes),
            _ => actions.push(Action::Show(bytes.to_vec())),
        }
    }

    fn show_prompt(&mut self, actions: &mut Vec<Action>) {
        self.stale = false;
        self.show(self.prompt.as_bytes(), actions);
        self.drawn = width(self.prompt.as_bytes());
        self.wrap(actions);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(actions: &[Action]) -> Vec<&str> {
        actions
            .iter()
            .filter_map(|action| match action {
                Action::Run(line) => Some(line.as_str()),
                _ => None,
            })
            .collect()
    }

    fn shown(actions: &[Action]) -> String {
        let bytes = actions
            .iter()
            .filter_map(|action| match action {
                Action::Show(bytes) => Some(bytes.clone()),
                _ => None,
            })
            .flatten()
            .collect::<Vec<_>>();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// All that `data` gives, step by step.
    fn all(console: &mut Console, data: &[u8]) -> Vec<Action> {
        let mut actions = console.input(data);
        while console.has_more() {
            actions.extend(console.resume());
        }
        actions
    }

    /// The line run by typing `keys` and Enter, after which the command ends.
    fn typed(console: &mut Console, keys: &str) -> String {
        let actions = all(console, format!("{keys}\r").as_bytes());
        let lines = runs(&actions).join("\n");
        console.finished(0);
        lines
    }

    fn guide(commands: &[&str], patterns: &[&str], directories: &[&str]) -> ConsoleGuide {
        let owned = |list: &[&str]| list.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
        ConsoleGuide {
            commands: owned(commands),
            patterns: owned(patterns),
            directories: owned(directories),
            ..Default::default()
        }
    }

    #[test]
    fn a_line_is_echoed_and_handed_out_on_enter() {
        let mut console = Console::new("root@db", true);
        assert!(shown(&console.start()).ends_with("root@db> "));
        let actions = console.input(b"ls -l\r\n");
        assert_eq!(runs(&actions), ["ls -l"]);
        assert_eq!(shown(&actions), "ls -l\r\n");
    }

    #[test]
    fn a_line_can_be_edited_and_keys_are_not_text() {
        let mut console = Console::new("db", true);
        let actions = console.input("lé\u{7f}x\u{8}s\u{1b}[A\u{1b}OP\r".as_bytes());
        assert_eq!(runs(&actions), ["ls"]);
        console.finished(0);
        assert_eq!(runs(&console.input(b"rm -rf\x15id\r")), ["id"]);
    }

    #[test]
    fn the_cursor_moves_and_edits_in_the_middle() {
        let mut console = Console::new("db", true);
        // Left, a letter in between, Delete, Home, End.
        assert_eq!(
            typed(&mut console, "lx\x1b[Ds\x1b[3~\x1b[H\x1b[F -l"),
            "ls -l"
        );
        // Ctrl-W, Ctrl-A, Ctrl-F, Ctrl-K.
        assert_eq!(
            typed(&mut console, "cat one two\x17\x01\x06\x06\x06\x0bs"),
            "cats"
        );
        // A character of two bytes, typed before another.
        assert_eq!(typed(&mut console, "é\x1b[Dü"), "üé");
        // Delete and Backspace at the ends do nothing.
        assert_eq!(typed(&mut console, "id\x1b[3~\x01\x7f"), "id");
    }

    #[test]
    fn earlier_lines_come_back() {
        let mut console = Console::new("db", true);
        typed(&mut console, "one");
        typed(&mut console, "two");
        console.input(b"dra");
        // Up past the oldest, down past the newest: what was being typed is back.
        let keys = "\x1b[A\x1b[A\x1b[A\x1b[B\x1b[B\x1b[B";
        assert_eq!(typed(&mut console, keys), "dra");
        assert_eq!(typed(&mut console, "\x1b[A\x1b[A\x1b[A!"), "one!");
        // With no terminal there are no keys, and nothing is remembered.
        let mut piped = Console::new("db", false);
        piped.input(b"id\n");
        assert!(piped.history.is_empty());
    }

    #[test]
    fn tab_completes_from_what_is_allowed() {
        let guide = guide(
            &["uptime"],
            &["systemctl status *", "systemctl restart nginx"],
            &["/var/log"],
        );
        let mut console = Console::new("db", true).with_guide(&guide);
        console.input(b"sy\t");
        assert_eq!(console.line, b"systemctl ");
        let listed = shown(&console.input(b"\t\t"));
        let times = listed.matches("systemctl restart nginx\r\n").count();
        assert_eq!(times, 1, "{listed:?}");
        assert!(listed.contains("systemctl status \r\n"), "{listed:?}");
        assert_eq!(typed(&mut console, "st\tx"), "systemctl status x");
        assert_eq!(typed(&mut console, "upt\t"), "uptime");
        assert_eq!(typed(&mut console, "cd\t"), "cd /var/log");
        // Nothing to offer: a space.
        assert_eq!(typed(&mut console, "ls\t-l"), "ls -l");
    }

    #[test]
    fn help_lists_what_is_allowed() {
        let mut console = Console::new("db", false).with_guide(&guide(&["id"], &[], &["/srv"]));
        let actions = console.input(b"help\nhelp\n");
        let lines = match actions.as_slice() {
            [Action::Help(lines)] => lines.clone(),
            _ => Vec::new(),
        };
        assert!(lines.contains(&"  id".to_owned()), "{actions:?}");
        assert!(lines.contains(&"  /srv".to_owned()), "{actions:?}");
        // The second is answered once the first has been said.
        assert!(matches!(console.finished(0).as_slice(), [Action::Help(_)]));
    }

    #[test]
    fn a_paste_into_the_middle_draws_the_line_once() {
        let mut console = Console::new("db", true);
        let drawn = shown(&console.input(b"abc\x01xyz"));
        assert_eq!(drawn.matches("\x1b[J").count(), 1, "{drawn:?}");
        assert!(drawn.contains("db> xyzabc"), "{drawn:?}");
    }

    #[test]
    fn the_prompt_says_where_it_is() {
        let mut console = Console::new("root@db", true);
        console.input(b"cd /srv\r");
        console.set_directory(Some("/srv"));
        assert_eq!(shown(&console.finished(0)), "root@db:/srv> ");
        console.set_directory(None);
        assert_eq!(shown(&console.finished(0)), "root@db> ");
    }

    #[test]
    fn a_line_longer_than_the_terminal_is_wide_is_followed_across_rows() {
        let mut console = Console::new("db", true);
        console.resize(10);
        console.start();
        // "db> " and six letters fill the first row.
        assert_eq!(shown(&console.input(b"abcdef")), "abcdef\r\n");
        console.input(b"gh");
        // Home: up a row, and past the prompt.
        assert_eq!(shown(&console.input(b"\x01")), "\x1b[1A\r\x1b[4C");
        assert_eq!(runs(&console.input(b"\r")), ["abcdefgh"]);
    }

    #[test]
    fn piped_input_runs_line_by_line_and_then_leaves() {
        let mut console = Console::new("db", false);
        assert!(console.start().is_empty());
        assert_eq!(console.input(b"id\n\nuptime"), [Action::Run("id".into())]);
        assert!(console.eof().is_empty());
        assert_eq!(console.finished(0), [Action::Run("uptime".into())]);
        assert_eq!(console.finished(3), [Action::Exit(3)]);
    }

    #[test]
    fn an_over_long_line_is_refused_whole() {
        let mut console = Console::new("db", false);
        let mut line = vec![b'a'; MAX_LINE + 1];
        line.push(b'\n');
        let actions = all(&mut console, &line);
        assert!(runs(&actions).is_empty());
        assert!(matches!(actions.as_slice(), [Action::Say(_)]));
    }

    #[test]
    fn what_keys_draw_is_given_out_a_step_at_a_time() {
        let mut console = Console::new("db", true);
        console.start();
        // Each Enter on an empty line leaves it and draws the prompt again.
        let one = "\r\ndb> ".len();
        let mut actions = console.input(&[b'\r'; 1000]);
        let mut total = 0;
        loop {
            let size = shown(&actions).len();
            assert!(size <= STEP * one, "{size}");
            total += size;
            if !console.has_more() {
                break;
            }
            actions = console.resume();
        }
        assert_eq!(total, 1000 * one);
        // The same for what was typed ahead of a command.
        console.input(b"sleep 9\r");
        assert!(console.input(&[0x0d; 1000]).is_empty());
        assert!(shown(&console.finished(0)).len() <= (STEP + 1) * one);
        assert!(console.has_more());
        // The end of input waits for all of it to be taken.
        assert!(console.eof().is_empty());
        let mut last = Vec::new();
        while console.has_more() {
            last = console.resume();
        }
        assert!(last.contains(&Action::Exit(0)), "{last:?}");
    }

    #[test]
    fn a_long_directory_is_shortened_in_the_prompt() {
        let mut console = Console::new("db", true);
        console.set_directory(Some(&format!("/{}/end", "a".repeat(500))));
        let prompt = shown(&console.finished(0));
        assert!(
            prompt.starts_with("db:...aaa") && prompt.ends_with("aaa/end> "),
            "{prompt}"
        );
        assert_eq!(prompt.len(), "db:> ".len() + MAX_SHOWN_DIRECTORY);
    }

    #[test]
    fn the_interrupt_and_end_keys() {
        let mut console = Console::new("db", true);
        console.input(b"sleep 9\r");
        assert_eq!(console.input(b"typed ahead\x03"), [Action::Interrupt]);
        assert!(runs(&console.finished(130)).is_empty());
        assert!(runs(&console.input(b"half\x03")).is_empty());
        assert!(console.input(b"\x04").contains(&Action::Exit(130)));
        assert!(console.input(b"id\r").is_empty());
    }
}
