//! `cd` for the restricted shell.
//!
//! Every command runs on a channel of its own, so there is no shell on the target to
//! remember where it is. Warpgate remembers it: `cd` asks the target where a path leads,
//! the policies are asked about that place, and each later command is started there. The
//! commands built here are Warpgate's own, and need a POSIX shell on the target.

use warpgate_common::{CommandLine, parse_command_line};

/// The longest directory remembered.
const MAX_DIRECTORY: usize = 4096;

/// What a line asks `cd` to do.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Move {
    Home,
    /// To where it was before.
    Back,
    To(String),
}

/// The line as a `cd` on its own, or `None` when it is something else, to be checked as a
/// command. `Err` says why that `cd` is not taken.
pub(super) fn parse_cd(line: &str) -> Option<Result<Move, &'static str>> {
    // `~` is not read as a path anywhere else, but this one use of it is habit.
    if line.split_whitespace().eq(["cd", "~"]) {
        return Some(Ok(Move::Home));
    }
    let parsed = parse_command_line(line).ok()?;
    let [words] = parsed.commands.as_slice() else {
        return None;
    };
    let (program, arguments) = words.split_first()?;
    if program != "cd" {
        return None;
    }
    let to = match arguments {
        [] => return Some(Ok(Move::Home)),
        [back] if back == "-" => return Some(Ok(Move::Back)),
        [option, ..] if option.starts_with('-') && option != "--" => {
            return Some(Err("cd: options are not taken"));
        }
        [dashes, to] if dashes == "--" => to,
        [to] => to,
        _ => return Some(Err("cd: give one directory")),
    };
    Some(if to.is_empty() {
        Err("cd: give a directory")
    } else {
        Ok(Move::To(to.clone()))
    })
}

/// One command made of `words`, quoted so a shell reads exactly them.
fn quoted(words: &[&str]) -> String {
    CommandLine {
        commands: vec![words.iter().map(|&word| word.to_owned()).collect()],
        operators: vec![],
    }
    .render()
}

/// Changes to `directory`, and succeeds only if that is where it then is: a link put in its
/// place since it was allowed does not take a command elsewhere.
fn enter(directory: &str) -> String {
    let change = quoted(&["cd", "-P", "--", directory]);
    let place = quoted(&[directory]);
    format!(r#"{change} && [ "$(pwd -P)" = {place} ]"#)
}

/// What to run to learn where `cd to` leads from `from`, links followed. It prints that.
pub(super) fn resolving_command(from: Option<&str>, to: &str) -> String {
    let look = format!("{} && pwd -P", quoted(&["cd", "-P", "--", to]));
    match from {
        Some(from) if !to.starts_with('/') => format!("{} || exit 1; {look}", enter(from)),
        _ => look,
    }
}

/// `command`, to be run in `directory` or not at all.
pub(super) fn command_in(directory: &str, command: &str) -> String {
    format!("{} || exit 126; {command}", enter(directory))
}

/// The directory `resolving_command` printed. `None` if it is not one that can be kept and
/// shown in a prompt.
pub(super) fn resolved_directory(printed: &[u8]) -> Option<String> {
    let printed = std::str::from_utf8(printed).ok()?;
    let printed = printed.strip_suffix('\n').unwrap_or(printed);
    // A startup file of the account may have printed something first.
    let line = printed.rsplit('\n').next()?;
    let line = line.strip_suffix('\r').unwrap_or(line);
    let usable =
        line.starts_with('/') && line.len() <= MAX_DIRECTORY && !line.chars().any(char::is_control);
    usable.then(|| line.to_owned())
}

/// Where the restricted shell is.
#[derive(Default)]
pub(super) struct Place {
    /// `None` is the home directory, where every command starts unless told otherwise.
    current: Option<String>,
    previous: Option<String>,
    moved: bool,
}

impl Place {
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// What `cd -` asks for. `None` when it has not been anywhere else.
    pub fn back(&self) -> Option<Move> {
        self.moved
            .then(|| self.previous.clone().map_or(Move::Home, Move::To))
    }

    pub fn go(&mut self, to: Option<String>) {
        self.previous = std::mem::replace(&mut self.current, to);
        self.moved = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cd_on_its_own_is_told_from_a_command() {
        let to = |path: &str| Some(Ok(Move::To(path.to_owned())));
        assert_eq!(parse_cd("cd"), Some(Ok(Move::Home)));
        assert_eq!(parse_cd("cd  ~"), Some(Ok(Move::Home)));
        assert_eq!(parse_cd("cd -"), Some(Ok(Move::Back)));
        assert_eq!(parse_cd("cd /var/log"), to("/var/log"));
        assert_eq!(parse_cd("cd -- -odd"), to("-odd"));
        assert_eq!(parse_cd("cd 'My Files'"), to("My Files"));
        assert!(matches!(parse_cd("cd -L /x"), Some(Err(_))));
        assert!(matches!(parse_cd("cd a b"), Some(Err(_))));
        assert!(matches!(parse_cd("cd ''"), Some(Err(_))));
        // Anything more is a command line, held to the rules like any other.
        for line in ["cdx", "echo cd", "cd /x && ls", "cd $HOME", "cd ~/x", "ls"] {
            assert_eq!(parse_cd(line), None, "{line}");
        }
    }

    #[test]
    fn what_is_run_quotes_the_directory() {
        assert_eq!(
            command_in("/srv/it's here", "ls -l"),
            r#"cd -P -- '/srv/it'\''s here' && [ "$(pwd -P)" = '/srv/it'\''s here' ] || exit 126; ls -l"#
        );
        assert_eq!(resolving_command(None, "a;b"), "cd -P -- 'a;b' && pwd -P");
        assert_eq!(
            resolving_command(Some("/srv"), "/etc"),
            "cd -P -- /etc && pwd -P"
        );
        assert_eq!(
            resolving_command(Some("/srv"), ".."),
            r#"cd -P -- /srv && [ "$(pwd -P)" = /srv ] || exit 1; cd -P -- .. && pwd -P"#
        );
    }

    /// A shell must end up where it is sent. Runs only where there is a `sh`.
    #[cfg(unix)]
    #[test]
    fn a_shell_runs_a_command_in_the_directory_or_not_at_all() {
        let run = |command: String| {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(command)
                .output()
                .expect("sh")
        };
        let found = run(resolving_command(None, "/"));
        assert_eq!(resolved_directory(&found.stdout).as_deref(), Some("/"));
        assert_eq!(run(command_in("/", "pwd -P")).stdout, b"/\n");
        let gone = run(command_in("/no/such/directory", "echo ran"));
        assert_eq!((gone.status.code(), gone.stdout), (Some(126), vec![]));
    }

    #[test]
    fn only_a_plain_absolute_path_is_taken_for_where_it_got_to() {
        let got = |printed: &[u8]| resolved_directory(printed);
        assert_eq!(got(b"/var/log\n").as_deref(), Some("/var/log"));
        assert_eq!(got(b"Welcome!\n/srv\r\n").as_deref(), Some("/srv"));
        for printed in [&b""[..], b"\n", b"relative\n", b"/a\x1b[2J\n", b"/a\xff\n"] {
            assert_eq!(got(printed), None, "{printed:?}");
        }
    }

    #[test]
    fn the_place_remembers_where_it_was() {
        let mut place = Place::default();
        assert_eq!(place.back(), None);
        place.go(Some("/srv".into()));
        assert_eq!(
            (place.current(), place.back()),
            (Some("/srv"), Some(Move::Home))
        );
        place.go(None);
        assert_eq!(
            (place.current(), place.back()),
            (None, Some(Move::To("/srv".into())))
        );
    }
}
