//! The restricted console: what someone who may not have a shell is given instead.
//!
//! A line editor and nothing more: each line it hands out is checked as a command and run on
//! its own. `SessionChannel::run_console` does the running.

use std::collections::VecDeque;

/// The longest line taken. A longer one is refused whole, never cut.
const MAX_LINE: usize = 4096;
/// What may be typed or piped in ahead of the command that is running.
const MAX_PENDING: usize = 64 * 1024;

const HELP: &str = "Type a command and press Enter. Each one is checked and runs on its own: \
                    the directory and variables do not carry over, and a command gets no \
                    input. `exit` leaves.";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// Bytes for the client's terminal.
    Show(Vec<u8>),
    /// A message of the console's own, on a line of its own.
    Say(String),
    /// A line to check and run. Answer with [`Console::finished`].
    Run(String),
    /// Stop the command that is running.
    Interrupt,
    /// End the console with this exit status.
    Exit(u32),
}

/// Inside what a cursor or function key sends, which is ignored.
#[derive(Default)]
enum Escape {
    #[default]
    None,
    Started,
    Sequence,
}

pub(super) struct Console {
    /// The client has a terminal: echo, editing and a prompt.
    terminal: bool,
    prompt: String,
    line: Vec<u8>,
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
}

impl Console {
    pub fn new(connected_to: &str, terminal: bool) -> Self {
        Self {
            terminal,
            prompt: format!("{connected_to}> "),
            line: Vec::new(),
            too_long: false,
            escape: Escape::None,
            after_cr: false,
            busy: false,
            pending: VecDeque::new(),
            eof: false,
            done: false,
            status: 0,
        }
    }

    pub fn start(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        self.show(
            b"Restricted console: there is no shell here. Type `help` for more.\r\n",
            &mut actions,
        );
        self.show_prompt(&mut actions);
        actions
    }

    /// What the client sent.
    pub fn input(&mut self, data: &[u8]) -> Vec<Action> {
        let mut actions = Vec::new();
        for &byte in data {
            if self.done {
                break;
            }
            if !self.busy {
                self.take(byte, &mut actions);
            } else if self.terminal && byte == 0x03 {
                // Only a terminal has an interrupt key: piped input is all text.
                self.pending.clear();
                actions.push(Action::Interrupt);
            } else if self.pending.len() < MAX_PENDING {
                self.pending.push_back(byte);
            } else {
                actions.push(Action::Say("too much input is waiting".into()));
                self.exit(1, &mut actions);
            }
        }
        actions
    }

    /// The command handed out has ended.
    pub fn finished(&mut self, status: u32) -> Vec<Action> {
        let mut actions = Vec::new();
        self.busy = false;
        self.status = status;
        self.show_prompt(&mut actions);
        while !self.busy && !self.done {
            let Some(byte) = self.pending.pop_front() else {
                break;
            };
            self.take(byte, &mut actions);
        }
        if self.eof {
            self.end_of_input(&mut actions);
        }
        actions
    }

    /// The client will send no more.
    pub fn eof(&mut self) -> Vec<Action> {
        self.eof = true;
        let mut actions = Vec::new();
        self.end_of_input(&mut actions);
        actions
    }

    /// With no more input coming, runs what is left and then leaves.
    fn end_of_input(&mut self, actions: &mut Vec<Action>) {
        if !self.busy && !self.done && (!self.line.is_empty() || self.too_long) {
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
            self.show(b"\r\n", actions);
            self.submit(actions);
            return;
        }
        if !self.terminal {
            self.push(byte);
            return;
        }
        match std::mem::take(&mut self.escape) {
            Escape::Started => {
                if byte == b'[' || byte == b'O' {
                    self.escape = Escape::Sequence;
                }
                return;
            }
            Escape::Sequence => {
                if !(0x40..=0x7e).contains(&byte) {
                    self.escape = Escape::Sequence;
                }
                return;
            }
            Escape::None => {}
        }
        match byte {
            0x1b => self.escape = Escape::Started,
            // Ctrl-C
            0x03 => {
                self.line.clear();
                self.too_long = false;
                self.show(b"^C\r\n", actions);
                self.show_prompt(actions);
            }
            // Ctrl-D
            0x04 => {
                if self.line.is_empty() && !self.too_long {
                    self.show(b"\r\n", actions);
                    self.exit(self.status, actions);
                }
            }
            // Ctrl-U
            0x15 => {
                while self.erase(actions) {}
                self.too_long = false;
            }
            0x08 | 0x7f => {
                self.erase(actions);
            }
            b'\t' => {
                if self.push(b' ') {
                    self.show(b" ", actions);
                }
            }
            0x00..=0x1f => {}
            _ => {
                if self.push(byte) {
                    self.show(&[byte], actions);
                }
            }
        }
    }

    /// Adds to the line. `false` when it is already as long as it may be.
    fn push(&mut self, byte: u8) -> bool {
        self.too_long |= self.line.len() >= MAX_LINE;
        if !self.too_long {
            self.line.push(byte);
        }
        !self.too_long
    }

    /// Takes the last character off the line. `false` when there is none.
    fn erase(&mut self, actions: &mut Vec<Action>) -> bool {
        if self.line.is_empty() {
            return false;
        }
        // A UTF-8 character: its continuation bytes and the byte that starts it.
        while let Some(byte) = self.line.pop() {
            if byte & 0xc0 != 0x80 {
                break;
            }
        }
        self.show(b"\x08 \x08", actions);
        true
    }

    fn submit(&mut self, actions: &mut Vec<Action>) {
        let line = std::mem::take(&mut self.line);
        if std::mem::take(&mut self.too_long) {
            return self.refuse("the line is too long to run", actions);
        }
        let Ok(line) = String::from_utf8(line) else {
            return self.refuse("the line is not valid UTF-8", actions);
        };
        match line.trim() {
            "" => self.show_prompt(actions),
            "exit" | "quit" | "logout" => self.exit(self.status, actions),
            "help" => {
                actions.push(Action::Say(HELP.into()));
                self.show_prompt(actions);
            }
            command => {
                self.busy = true;
                actions.push(Action::Run(command.to_owned()));
            }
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
        if self.terminal {
            actions.push(Action::Show(bytes.to_vec()));
        }
    }

    fn show_prompt(&self, actions: &mut Vec<Action>) {
        self.show(self.prompt.as_bytes(), actions);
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
        let actions = console.input(&line);
        assert!(runs(&actions).is_empty());
        assert!(matches!(actions.as_slice(), [Action::Say(_)]));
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
