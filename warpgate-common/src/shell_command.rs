//! A strict reader of POSIX shell command lines, for command control.
//!
//! It understands only what it can be sure a POSIX shell understands the same way: plain
//! words, quoted text, and the operators `|`, `;`, `&&` and `||`. Everything else that a
//! shell would act on (substitutions, expansions, globs, redirections, background jobs,
//! line breaks, keywords, assignments) is refused rather than guessed at.
//!
//! What was read is written back out in one canonical, quoted form, and that form is what
//! reaches the target: the shell there is given nothing that was not understood here.

use std::fmt;

/// The words a shell reads as syntax where a command name is expected.
const KEYWORDS: &[&str] = &[
    "!", "{", "}", "[[", "]]", "case", "coproc", "do", "done", "elif", "else", "esac", "fi", "for",
    "function", "if", "in", "select", "then", "time", "until", "while",
];

/// Unquoted characters a shell acts on. Tokens made of the operators are read before these
/// are looked at.
const SPECIAL: &[char] = &[
    '$', '`', '\\', '(', ')', '{', '}', '[', ']', '*', '?', '~', '#', '&', '<', '>', '!',
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellOperator {
    /// `|`
    Pipe,
    /// `;`
    Then,
    /// `&&`
    And,
    /// `||`
    Or,
}

impl ShellOperator {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pipe => "|",
            Self::Then => ";",
            Self::And => "&&",
            Self::Or => "||",
        }
    }
}

/// A command line as it was understood: commands, and what joins each to the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLine {
    /// Each command's words, the program first. Never empty.
    pub commands: Vec<Vec<String>>,
    /// One fewer than the commands.
    pub operators: Vec<ShellOperator>,
}

impl CommandLine {
    /// The canonical form: every word that is not obviously plain is quoted.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (index, words) in self.commands.iter().enumerate() {
            if let Some(operator) = index.checked_sub(1).and_then(|i| self.operators.get(i)) {
                out.push(' ');
                out.push_str(operator.as_str());
                out.push(' ');
            }
            for (position, word) in words.iter().enumerate() {
                if position > 0 {
                    out.push(' ');
                }
                quote_into(&mut out, word);
            }
        }
        out
    }
}

/// Why a command line was not understood.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellRefusal {
    ControlCharacter,
    Special(char),
    InsideDoubleQuotes(char),
    UnclosedQuote,
    EmptyCommand,
    Keyword,
    Assignment,
}

impl fmt::Display for ShellRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ControlCharacter => f.write_str("it contains a line break or control character"),
            Self::Special(c) => write!(f, "it uses an unquoted {c}"),
            Self::InsideDoubleQuotes(c) => write!(f, "it uses {c} inside double quotes"),
            Self::UnclosedQuote => f.write_str("a quote is not closed"),
            Self::EmptyCommand => f.write_str("a command in it is empty"),
            Self::Keyword => f.write_str("it uses a shell keyword"),
            Self::Assignment => f.write_str("it sets a variable before a command"),
        }
    }
}

/// How much of a `*` an unquoted word holds, when `*` is allowed at all (in rule patterns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stars {
    None,
    /// The word is `*`.
    One,
    /// The word is `**`.
    Rest,
    /// The word ends in one `*`, which is left out of the text.
    Suffix,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Word {
    pub text: String,
    pub stars: Stars,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(Word),
    Operator(ShellOperator),
}

/// A word while it is being read.
#[derive(Default)]
struct Reading {
    text: String,
    /// Started, even if still empty (`''`).
    started: bool,
    /// Unquoted `*` seen, as byte positions in `text` where they were.
    stars: Vec<usize>,
}

impl Reading {
    fn push(&mut self, c: char) {
        self.started = true;
        self.text.push(c);
    }

    fn finish(&mut self, tokens: &mut Vec<Token>) -> Result<(), ShellRefusal> {
        let Self {
            text,
            started,
            stars,
        } = std::mem::take(self);
        if !started {
            return Ok(());
        }
        let length = text.len();
        let (text, stars) = match stars.as_slice() {
            [] => (text, Stars::None),
            [0] if length == 1 => (String::new(), Stars::One),
            [0, 1] if length == 2 => (String::new(), Stars::Rest),
            &[at] if at + 1 == length => {
                let mut text = text;
                text.pop();
                (text, Stars::Suffix)
            }
            _ => return Err(ShellRefusal::Special('*')),
        };
        tokens.push(Token::Word(Word { text, stars }));
        Ok(())
    }
}

fn tokenize(input: &str, stars_allowed: bool) -> Result<Vec<Token>, ShellRefusal> {
    if input.chars().any(char::is_control) {
        return Err(ShellRefusal::ControlCharacter);
    }
    let mut tokens = vec![];
    let mut word = Reading::default();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' => word.finish(&mut tokens)?,
            '\'' => {
                word.started = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err(ShellRefusal::UnclosedQuote),
                    }
                }
            }
            '"' => {
                word.started = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some(c @ ('$' | '`' | '\\' | '!')) => {
                            return Err(ShellRefusal::InsideDoubleQuotes(c));
                        }
                        Some(c) => word.push(c),
                        None => return Err(ShellRefusal::UnclosedQuote),
                    }
                }
            }
            '|' | ';' | '&' => {
                word.finish(&mut tokens)?;
                let doubled = chars.peek() == Some(&c);
                let operator = match (c, doubled) {
                    ('|', false) => ShellOperator::Pipe,
                    ('|', true) => ShellOperator::Or,
                    (';', false) => ShellOperator::Then,
                    ('&', true) => ShellOperator::And,
                    // `;;`, and `&` on its own (a background job).
                    _ => return Err(ShellRefusal::Special(c)),
                };
                if doubled {
                    chars.next();
                }
                tokens.push(Token::Operator(operator));
            }
            '*' if stars_allowed => {
                word.stars.push(word.text.len());
                word.push('*');
            }
            c if SPECIAL.contains(&c) => return Err(ShellRefusal::Special(c)),
            c => word.push(c),
        }
    }
    word.finish(&mut tokens)?;
    Ok(tokens)
}

/// Whether a shell would take `program` for something other than the name of a command.
fn check_program(program: &str) -> Result<(), ShellRefusal> {
    if program.is_empty() {
        Err(ShellRefusal::EmptyCommand)
    } else if KEYWORDS.contains(&program) {
        Err(ShellRefusal::Keyword)
    } else if program.contains('=') {
        Err(ShellRefusal::Assignment)
    } else {
        Ok(())
    }
}

/// Read a command line, or say why it cannot be read safely.
pub fn parse_command_line(input: &str) -> Result<CommandLine, ShellRefusal> {
    let mut commands = vec![];
    let mut operators = vec![];
    let mut words: Vec<String> = vec![];
    for token in tokenize(input, false)? {
        match token {
            Token::Word(word) => {
                if words.is_empty() {
                    check_program(&word.text)?;
                }
                words.push(word.text);
            }
            Token::Operator(operator) => {
                if words.is_empty() {
                    return Err(ShellRefusal::EmptyCommand);
                }
                commands.push(std::mem::take(&mut words));
                operators.push(operator);
            }
        }
    }
    if words.is_empty() {
        return Err(ShellRefusal::EmptyCommand);
    }
    commands.push(words);
    Ok(CommandLine {
        commands,
        operators,
    })
}

/// The words of one rule pattern: a single command, in which `*` may appear.
pub(crate) fn parse_pattern_words(input: &str) -> Result<Vec<Word>, ShellRefusal> {
    let words = tokenize(input, true)?
        .into_iter()
        .map(|token| match token {
            Token::Word(word) => Ok(word),
            Token::Operator(operator) => Err(ShellRefusal::Special(
                operator.as_str().chars().next().unwrap_or(';'),
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    match words.first() {
        None => Err(ShellRefusal::EmptyCommand),
        Some(program) if program.stars != Stars::None => Err(ShellRefusal::Special('*')),
        Some(program) => {
            check_program(&program.text)?;
            Ok(words)
        }
    }
}

/// Append `word` so that a POSIX shell reads exactly it.
fn quote_into(out: &mut String, word: &str) {
    let plain = !word.is_empty()
        // zsh expands a leading `=` into the path of a command.
        && !word.starts_with('=')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain {
        out.push_str(word);
        return;
    }
    out.push('\'');
    for c in word.chars() {
        if c == '\'' {
            out.push_str(r"'\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(input: &str) -> Vec<Vec<String>> {
        parse_command_line(input).expect(input).commands
    }

    #[test]
    fn plain_and_quoted_words_are_read_as_a_shell_reads_them() {
        assert_eq!(words("ls -la /var/log"), [["ls", "-la", "/var/log"]]);
        assert_eq!(words("  ls   -l  "), [["ls", "-l"]]);
        assert_eq!(words("grep 'a b;c|d $x' f"), [["grep", "a b;c|d $x", "f"]]);
        assert_eq!(words(r#"echo "it's > here""#), [["echo", "it's > here"]]);
        assert_eq!(words("r''m x"), [["rm", "x"]]);
        assert_eq!(words("printf '' a"), [["printf", "", "a"]]);
    }

    #[test]
    fn operators_separate_commands() {
        let line = parse_command_line("a x|b;c && d||e").expect("readable");
        assert_eq!(line.commands.len(), 5);
        assert_eq!(
            line.operators,
            [
                ShellOperator::Pipe,
                ShellOperator::Then,
                ShellOperator::And,
                ShellOperator::Or
            ]
        );
        assert_eq!(line.render(), "a x | b ; c && d || e");
    }

    #[test]
    fn everything_else_a_shell_would_act_on_is_refused() {
        for input in [
            "echo $HOME",
            "echo ${HOME}",
            "echo $(id)",
            "echo `id`",
            "echo \"$(id)\"",
            "echo \"`id`\"",
            "echo \"a\\b\"",
            "echo a\\ b",
            "ls *",
            "ls a?c",
            "ls [ab]",
            "ls ~",
            "ls {a,b}",
            "cat < f",
            "cat <<EOF",
            "cat <(id)",
            "id > f",
            "id >> f",
            "id 2>&1",
            "id &",
            "id & rm x",
            "id |& cat",
            "(id)",
            "{ id; }",
            "! id",
            "time id",
            "if id; then id; fi",
            "for i in a; do id; done",
            "A=1 id",
            "id\nrm x",
            "id\r",
            "id\tx",
            "id\0",
            "id # rm",
            "echo !!",
            "a ;; b",
            "; id",
            "id ;",
            "id &&",
            "| id",
            "a && && b",
            "",
            "   ",
            "''",
            "'unclosed",
            "\"unclosed",
        ] {
            assert!(parse_command_line(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn the_canonical_form_reads_back_the_same() {
        for input in [
            "ls -la /var/log",
            "grep 'a b' /etc/hosts | head -n 3",
            "echo \"it's\" '\"q\"' '' '$x' '*' 'a;b' '=ls'",
            "echo héllo ^x %1",
            "'ls' '-l' && echo done",
        ] {
            let line = parse_command_line(input).expect(input);
            let rendered = line.render();
            assert_eq!(
                parse_canonical(&rendered),
                line,
                "{input:?} -> {rendered:?}"
            );
        }
    }

    /// The canonical form uses `'\''`, a backslash outside quotes, which the reader of user
    /// input refuses. Read it with that one sequence undone.
    fn parse_canonical(rendered: &str) -> CommandLine {
        parse_command_line(&rendered.replace(r"'\''", "'\"'\"'")).expect(rendered)
    }

    /// A shell must read the canonical form back into the words that were understood. Runs
    /// only where there is a `sh`.
    #[cfg(unix)]
    #[test]
    fn a_shell_reads_the_canonical_form_as_it_was_understood() {
        let cases = [
            vec!["a b", "it's", "\"q\"", "$HOME", "$(id)", "`id`"],
            vec!["*", "?", "~", "a;b", "a|b", "a&&b", ">f", "<f"],
            vec!["\\", "a\\nb", "!", "!!", "#x", "{a,b}", "[ab]", "=ls"],
            vec!["", "héllo", "^x", "%1", "-n", "--", "a=b"],
        ];
        for arguments in cases {
            let mut command = vec!["printf".to_owned(), "%s\\0".to_owned()];
            command.extend(arguments.iter().map(|&a| a.to_owned()));
            let line = CommandLine {
                commands: vec![command],
                operators: vec![],
            };
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(line.render())
                .output()
                .expect("sh");
            let read = output
                .stdout
                .split(|&b| b == 0)
                .map(|w| String::from_utf8_lossy(w).into_owned())
                .collect::<Vec<_>>();
            assert_eq!(&read[..read.len() - 1], arguments, "{}", line.render());
        }
    }

    /// Whatever the input, reading it does not panic, and what is read renders to something
    /// that reads the same.
    #[test]
    fn arbitrary_input_is_either_refused_or_round_trips() {
        const ALPHABET: &[char] = &[
            'a', 'b', ' ', ' ', '\'', '"', '|', ';', '&', '*', '$', '\\', '=', '-', '/', '\n', 'é',
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..20_000 {
            let mut input = String::new();
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let mut bits = state;
            for _ in 0..(state % 12) {
                input.push(ALPHABET[(bits % ALPHABET.len() as u64) as usize]);
                bits = bits.rotate_right(5) ^ 0x5555;
            }
            if let Ok(line) = parse_command_line(&input) {
                assert_eq!(parse_canonical(&line.render()), line, "{input:?}");
            }
            let _ = parse_pattern_words(&input);
        }
    }
}
