//! Query control for database targets: what SQL a connection may send.
//!
//! This is a guardrail in front of the database, not a replacement for its grants: the text is
//! read by a small lexer, not by the server's own grammar. What it does not recognise is
//! refused, and the database account's permissions remain the boundary. Views, functions and
//! synonyms reach tables without naming them.

use std::collections::HashSet;
use std::fmt;

use poem_openapi::{Enum, Object};
use serde::{Deserialize, Serialize};

/// The only rule format there is.
pub const DATABASE_RULES_VERSION: u32 = 1;
/// The longest query looked at. A longer one is refused, never cut.
pub const MAX_SQL_LENGTH: usize = 1 << 20;
/// The deepest nesting of brackets looked at.
const MAX_SQL_DEPTH: usize = 64;
const MAX_LIST: usize = 100;
const MAX_LIST_ENTRY: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDialect {
    Postgres,
    MySql,
}

/// A kind of statement a rule can allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[oai(rename = "SqlStatementKind")]
pub enum SqlStatementKind {
    #[oai(rename = "select")]
    Select,
    #[oai(rename = "insert")]
    Insert,
    #[oai(rename = "update")]
    Update,
    #[oai(rename = "delete")]
    Delete,
    /// Creating, changing and dropping objects.
    #[oai(rename = "ddl")]
    Ddl,
    /// `GRANT` and `REVOKE`.
    #[oai(rename = "grant")]
    Grant,
    #[oai(rename = "transaction")]
    Transaction,
    /// `SET`, `RESET`, `USE` and the like.
    #[oai(rename = "session")]
    Session,
    #[oai(rename = "show")]
    Show,
    #[oai(rename = "explain")]
    Explain,
    /// `CALL` and `DO`, which run code this cannot read.
    #[oai(rename = "call")]
    Call,
    /// `VACUUM`, `ANALYZE`, `LOCK` and the like.
    #[oai(rename = "maintenance")]
    Maintenance,
}

impl SqlStatementKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Ddl => "ddl",
            Self::Grant => "grant",
            Self::Transaction => "transaction",
            Self::Session => "session",
            Self::Show => "show",
            Self::Explain => "explain",
            Self::Call => "call",
            Self::Maintenance => "maintenance",
        }
    }

    const fn writes(self) -> bool {
        matches!(
            self,
            Self::Insert
                | Self::Update
                | Self::Delete
                | Self::Ddl
                | Self::Grant
                | Self::Call
                | Self::Maintenance
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[oai(rename = "SqlFunctionMode")]
pub enum SqlFunctionMode {
    /// Only functions known to do nothing but compute, and the extra ones named.
    #[default]
    #[oai(rename = "safe_list")]
    SafeList,
    #[oai(rename = "any")]
    Any,
}

/// Which way PostgreSQL's `COPY` may move rows, to or from the client only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[oai(rename = "SqlCopyMode")]
pub enum SqlCopyMode {
    #[default]
    #[oai(rename = "deny")]
    Deny,
    #[oai(rename = "out")]
    Out,
    #[oai(rename = "in")]
    In,
    #[oai(rename = "both")]
    Both,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Object)]
#[serde(default, deny_unknown_fields)]
#[oai(rename = "SqlFunctionControl", deny_unknown_fields)]
pub struct SqlFunctionControl {
    #[oai(default)]
    pub mode: SqlFunctionMode,
    /// More functions for the safe list, as `name` or `schema.name`.
    #[oai(default)]
    pub extra: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Object)]
#[serde(default, deny_unknown_fields)]
#[oai(rename = "SqlTableControl", deny_unknown_fields)]
pub struct SqlTableControl {
    /// Tables that may not be named: `table`, `schema.table` or `schema.*`. A guardrail only.
    #[oai(default)]
    pub deny: Vec<String>,
}

/// What a database connection may send. Everything left out is refused.
// `functions` and `tables` have no `oai(default)`, to keep generated clients to one type each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Object)]
#[serde(default, deny_unknown_fields)]
#[oai(rename = "DatabaseControlRules", deny_unknown_fields)]
pub struct DatabaseControlRules {
    #[oai(default = "current_version")]
    pub version: u32,
    /// Nothing may change data or objects.
    #[oai(default)]
    pub read_only: bool,
    /// The databases that may be used; any if empty.
    #[oai(default)]
    pub databases: Vec<String>,
    #[oai(default)]
    pub statements: Vec<SqlStatementKind>,
    pub functions: SqlFunctionControl,
    pub tables: SqlTableControl,
    #[oai(default)]
    pub copy: SqlCopyMode,
}

const fn current_version() -> u32 {
    DATABASE_RULES_VERSION
}

impl Default for DatabaseControlRules {
    fn default() -> Self {
        Self {
            version: DATABASE_RULES_VERSION,
            read_only: false,
            databases: Vec::new(),
            statements: Vec::new(),
            functions: SqlFunctionControl::default(),
            tables: SqlTableControl::default(),
            copy: SqlCopyMode::Deny,
        }
    }
}

/// Why SQL is refused. Carries names at most, never the text of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlRefusal {
    Unreadable(&'static str),
    Statement(String),
    Kind(SqlStatementKind),
    ReadOnly,
    Function(String),
    Table(String),
    Database(String),
    Setting(String),
    Copy,
    /// Shows the server's own data: other connections' queries, statistics or passwords.
    /// A list of databases or tables cannot narrow it.
    ServerWide,
}

impl fmt::Display for SqlRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(why) => write!(f, "query control cannot read it safely: {why}"),
            Self::Statement(word) => write!(f, "{word} statements are not understood"),
            Self::Kind(kind) => write!(f, "{} statements are not allowed", kind.as_str()),
            Self::ReadOnly => f.write_str("this connection may only read"),
            Self::Function(name) => write!(f, "the function {name} is not allowed"),
            Self::Table(name) => write!(f, "the table {name} is denied"),
            Self::Database(name) => write!(f, "the database {name} is not allowed"),
            Self::Setting(name) => write!(f, "the setting {name} may not be changed"),
            Self::Copy => f.write_str("this COPY is not allowed"),
            Self::ServerWide => f.write_str(
                "it shows the server's own data, which a limit on databases or tables \
                     does not open",
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// A bare word: in lower case, and as written.
    Word(String, String),
    /// A quoted identifier, as written.
    Name(String),
    Text(String),
    Number,
    Symbol(char),
}

impl Token {
    fn name(&self) -> Option<&str> {
        match self {
            Self::Word(name, _) | Self::Name(name) => Some(name),
            _ => None,
        }
    }

    /// The name with its case, which MySQL tells databases apart by.
    fn written(&self) -> Option<&str> {
        match self {
            Self::Word(_, name) | Self::Name(name) => Some(name),
            _ => None,
        }
    }
}

struct Lexer {
    chars: Vec<char>,
    at: usize,
    dialect: SqlDialect,
}

const UNCLOSED: SqlRefusal = SqlRefusal::Unreadable("a quote or comment is not closed");

/// PostgreSQL keeps the first 63 bytes of an identifier.
fn identifier(mut name: String, dialect: SqlDialect) -> String {
    if dialect == SqlDialect::Postgres && name.len() > 63 {
        let mut end = 63;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
    }
    name
}

const fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii()
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn skip_while(&mut self, matches: impl Fn(char) -> bool) {
        while self.peek(0).is_some_and(&matches) {
            self.at += 1;
        }
    }

    /// How far ahead the quote is that carries on a PostgreSQL literal just closed:
    /// `'a'` on one line and `'b'` on a later one are one string, read the way the first is.
    fn continuation(&self) -> Option<usize> {
        let mut ahead = 0;
        let mut new_line = false;
        loop {
            match self.peek(ahead)? {
                '\n' | '\r' => new_line = true,
                ' ' | '\t' | '\x0b' | '\x0c' => {}
                '-' if self.peek(ahead + 1) == Some('-') => {
                    while self.peek(ahead).is_some_and(|c| c != '\n' && c != '\r') {
                        ahead += 1;
                    }
                    continue;
                }
                '\'' if new_line => return Some(ahead),
                _ => return None,
            }
            ahead += 1;
        }
    }

    /// The text up to the closing quote; a doubled quote stands for itself.
    fn quoted(&mut self, quote: char, backslash: bool) -> Result<String, SqlRefusal> {
        self.at += 1;
        let mut text = String::new();
        loop {
            let c = self.peek(0).ok_or(UNCLOSED)?;
            self.at += 1;
            if backslash && c == '\\' {
                text.push(self.peek(0).ok_or(UNCLOSED)?);
                self.at += 1;
            } else if c != quote {
                text.push(c);
            } else if self.peek(0) == Some(quote) {
                text.push(quote);
                self.at += 1;
            } else if quote == '\''
                && self.dialect == SqlDialect::Postgres
                && let Some(ahead) = self.continuation()
            {
                self.at += ahead + 1;
            } else {
                return Ok(text);
            }
        }
    }

    fn block_comment(&mut self) -> Result<(), SqlRefusal> {
        let mysql = self.dialect == SqlDialect::MySql;
        if mysql
            && (matches!(self.peek(2), Some('!' | '+'))
                || (self.peek(2) == Some('M') && self.peek(3) == Some('!')))
        {
            // MySQL and MariaDB run what is in these.
            return Err(SqlRefusal::Unreadable(
                "executable comments are not allowed",
            ));
        }
        self.at += 2;
        let mut depth = 1usize;
        while depth > 0 {
            match (self.peek(0), self.peek(1)) {
                (Some('*'), Some('/')) => {
                    depth -= 1;
                    self.at += 2;
                }
                // Only PostgreSQL nests comments.
                (Some('/'), Some('*')) if !mysql => {
                    depth += 1;
                    self.at += 2;
                }
                (Some(_), _) => self.at += 1,
                (None, _) => return Err(UNCLOSED),
            }
        }
        Ok(())
    }

    /// `$tag$ ... $tag$`, if one starts here.
    fn dollar_quoted(&mut self) -> Result<Option<String>, SqlRefusal> {
        if self.peek(1).is_some_and(|c| c.is_ascii_digit()) {
            return Ok(None);
        }
        // PostgreSQL puts no limit on the length of a tag.
        let mut length = 1;
        while self
            .peek(length)
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || !c.is_ascii())
        {
            length += 1;
        }
        if self.peek(length) != Some('$') {
            return Ok(None);
        }
        let body = self.at + length + 1;
        let tag = self.chars.get(self.at..body).ok_or(UNCLOSED)?.to_vec();
        let end = self
            .chars
            .get(body..)
            .and_then(|rest| rest.windows(tag.len()).position(|part| part == tag))
            .ok_or(UNCLOSED)?;
        let text = self.chars.iter().skip(body).take(end).collect();
        self.at = body + end + tag.len();
        Ok(Some(text))
    }

    /// Whether the last token is a name with nothing after it.
    fn directly_follows_name(&self, tokens: &[Token]) -> bool {
        matches!(tokens.last(), Some(Token::Word(..) | Token::Name(_)))
            && self
                .at
                .checked_sub(1)
                .and_then(|at| self.chars.get(at))
                .is_some_and(|&c| is_name_char(c) || c == '`' || c == '"')
    }

    /// Whether `name.` stands right before, with nothing between.
    fn follows_name_and_dot(&self) -> bool {
        let back = |by: usize| {
            self.at
                .checked_sub(by)
                .and_then(|at| self.chars.get(at))
                .copied()
        };
        back(1) == Some('.') && back(2).is_some_and(|c| is_name_char(c) || c == '`')
    }

    /// Skips a number. Says whether letters right after it could make the whole a name in
    /// MySQL: not after a decimal point or an exponent, where `1e5into` is `1e5 into`.
    fn number(&mut self) -> bool {
        if self.peek(0) == Some('0') && matches!(self.peek(1), Some('x' | 'X')) {
            self.at += 2;
            self.skip_while(|c| c.is_ascii_hexdigit());
            return true;
        }
        let mut plain = true;
        while let Some(c) = self.peek(0).filter(|c| c.is_ascii_digit() || *c == '.') {
            plain &= c != '.';
            self.at += 1;
        }
        if matches!(self.peek(0), Some('e' | 'E')) {
            let sign = usize::from(matches!(self.peek(1), Some('+' | '-')));
            if self.peek(1 + sign).is_some_and(|c| c.is_ascii_digit()) {
                self.at += 1 + sign;
                self.skip_while(|c| c.is_ascii_digit());
                plain = false;
            }
        }
        plain
    }

    fn word(&mut self) -> Result<Token, SqlRefusal> {
        let pg = self.dialect == SqlDialect::Postgres;
        let start = self.at;
        self.skip_while(is_name_char);
        let written = self
            .chars
            .iter()
            .skip(start)
            .take(self.at - start)
            .collect::<String>();
        let word = written.to_lowercase();
        Ok(match (word.as_str(), self.peek(0)) {
            ("e", Some('\'')) if pg => Token::Text(self.quoted('\'', true)?),
            ("u", Some('&')) if pg && matches!(self.peek(1), Some('\'' | '"')) => {
                return Err(SqlRefusal::Unreadable("U& escapes are not allowed"));
            }
            ("b" | "x" | "n", Some('\'')) => Token::Text(self.quoted('\'', !pg)?),
            _ => Token::Word(
                identifier(word, self.dialect),
                identifier(written, self.dialect),
            ),
        })
    }

    fn tokens(mut self) -> Result<Vec<Token>, SqlRefusal> {
        let pg = self.dialect == SqlDialect::Postgres;
        let mut tokens = Vec::new();
        while let Some(c) = self.peek(0) {
            match c {
                '\0' => return Err(SqlRefusal::Unreadable("it contains a NUL byte")),
                ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' => self.at += 1,
                // MySQL wants a space after the dashes: `1 --1` is arithmetic there.
                '-' if self.peek(1) == Some('-')
                    && (pg
                        || self
                            .peek(2)
                            .is_none_or(|c| c == ' ' || c.is_ascii_control())) =>
                {
                    // Only PostgreSQL ends it at a carriage return too.
                    self.skip_while(|c| c != '\n' && !(pg && c == '\r'));
                }
                '#' if !pg => self.skip_while(|c| c != '\n'),
                '/' if self.peek(1) == Some('*') => self.block_comment()?,
                '\'' => tokens.push(Token::Text(self.quoted('\'', !pg)?)),
                '"' if pg => {
                    let name = self.quoted('"', false)?;
                    tokens.push(Token::Name(identifier(name, self.dialect)));
                }
                '"' => tokens.push(Token::Text(self.quoted('"', true)?)),
                '`' if !pg => tokens.push(Token::Name(self.quoted('`', false)?)),
                '$' if pg => {
                    if let Some(text) = self.dollar_quoted()? {
                        tokens.push(Token::Text(text));
                    } else {
                        self.at += 1;
                        tokens.push(Token::Symbol('$'));
                    }
                }
                // Newer MySQL reads `$$ ... $$` as text, older as a name.
                '$' => {
                    return Err(SqlRefusal::Unreadable("a name cannot start with $"));
                }
                '{' | '}' if !pg => {
                    return Err(SqlRefusal::Unreadable("ODBC escapes are not allowed"));
                }
                '.' if self.peek(1).is_some_and(|c| c.is_ascii_digit())
                    && !self.directly_follows_name(&tokens) =>
                {
                    self.number();
                    tokens.push(Token::Number);
                }
                c if !pg && c.is_ascii_digit() && self.follows_name_and_dot() => {
                    tokens.push(self.word()?);
                }
                c if c.is_ascii_digit() => {
                    let start = self.at;
                    let may_be_name = self.number();
                    // MySQL reads `1abc` as one name.
                    if !pg && may_be_name && self.peek(0).is_some_and(is_name_char) {
                        self.at = start;
                        tokens.push(self.word()?);
                    } else {
                        tokens.push(Token::Number);
                    }
                }
                c if c.is_ascii_alphabetic() || c == '_' || c == '$' || !c.is_ascii() => {
                    tokens.push(self.word()?);
                }
                c => {
                    self.at += 1;
                    tokens.push(Token::Symbol(c));
                }
            }
        }
        Ok(tokens)
    }
}

fn word(tokens: &[Token], at: usize) -> Option<&str> {
    match tokens.get(at) {
        Some(Token::Word(word, _)) => Some(word),
        _ => None,
    }
}

fn symbol(tokens: &[Token], at: usize, symbol: char) -> bool {
    tokens.get(at) == Some(&Token::Symbol(symbol))
}

fn has_word(tokens: &[Token], wanted: &[&str]) -> bool {
    (0..tokens.len()).any(|at| word(tokens, at).is_some_and(|word| wanted.contains(&word)))
}

/// Cuts a query into statements at the semicolons outside brackets.
fn statements(tokens: &[Token]) -> Result<Vec<&[Token]>, SqlRefusal> {
    let unbalanced = SqlRefusal::Unreadable("its brackets do not match");
    let mut depth = 0usize;
    let mut start = 0;
    let mut found = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        match token {
            Token::Symbol('(' | '[') => {
                depth += 1;
                if depth > MAX_SQL_DEPTH {
                    return Err(SqlRefusal::Unreadable("it is nested too deeply"));
                }
            }
            Token::Symbol(')' | ']') => depth = depth.checked_sub(1).ok_or(unbalanced.clone())?,
            Token::Symbol(';') if depth == 0 => {
                found.extend(tokens.get(start..at).filter(|part| !part.is_empty()));
                start = at + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(unbalanced);
    }
    found.extend(tokens.get(start..).filter(|part| !part.is_empty()));
    Ok(found)
}

/// Where the bracketed group opening at `open` ends.
fn past_group(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0usize;
    for (at, token) in tokens.iter().enumerate().skip(open) {
        match token {
            Token::Symbol('(') => depth += 1,
            Token::Symbol(')') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return at + 1;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

/// A dotted name starting at `at`, and where it ends.
fn chain_at(tokens: &[Token], mut at: usize) -> (Vec<&str>, usize) {
    let mut chain = Vec::new();
    while let Some(name) = tokens.get(at).and_then(Token::name) {
        chain.push(name);
        at += 1;
        if !symbol(tokens, at, '.') {
            break;
        }
        at += 1;
    }
    (chain, at)
}

/// Where in a list of tables a MySQL statement is, inside one pair of brackets.
#[derive(Clone, Copy, Default)]
struct Place {
    /// In a list of tables.
    list: bool,
    /// The list was opened by `FROM` or a join, which can have conditions.
    joined: bool,
    /// In such a condition, where columns are named.
    condition: bool,
    /// In the arguments of a function that takes a `FROM` of its own.
    arguments: bool,
    /// Past the start of a query, whose clause words end a list of tables. Elsewhere they
    /// are options, as in `SET DEFAULT` or `UNION=(...)`.
    query: bool,
}

impl Place {
    const fn open(&mut self, joined: bool) {
        self.list = true;
        self.joined = joined;
        self.condition = false;
        self.arguments = false;
    }
}

/// The bracket of an index hint that starts at `at`: `USE INDEX FOR ORDER BY (...)`.
fn index_hint(tokens: &[Token], at: usize) -> Option<usize> {
    if !matches!(word(tokens, at), Some("use" | "force" | "ignore"))
        || !matches!(word(tokens, at + 1), Some("index" | "key"))
    {
        return None;
    }
    let mut next = at + 2;
    if word(tokens, next) == Some("for") {
        next += match (word(tokens, next + 1), word(tokens, next + 2)) {
            (Some("join"), _) => 2,
            (Some("order" | "group"), Some("by")) => 3,
            _ => return None,
        };
    }
    symbol(tokens, next, '(').then_some(next)
}

/// For each token of a MySQL statement, whether a table is named there, so that a dotted
/// name is a database and its table rather than a table and its column. It errs towards
/// yes: everything between `FROM` and the next clause counts, whatever stands in it.
fn table_positions(tokens: &[Token]) -> Vec<bool> {
    let first = word(tokens, 0).unwrap_or_default();
    // These name objects all through.
    let always = matches!(first, "grant" | "revoke" | "show");
    let starts_in_list = !matches!(
        first,
        "select" | "with" | "values" | "delete" | "set" | "do"
    );
    let query = matches!(
        first,
        "select" | "with" | "values" | "insert" | "replace" | "update" | "delete" | "set" | "do"
    );
    // Beside a dot or after `@` a word is a name, even one that is reserved elsewhere.
    let is_name = |at: usize| {
        symbol(tokens, at + 1, '.')
            || at
                .checked_sub(1)
                .is_some_and(|before| symbol(tokens, before, '.') || symbol(tokens, before, '@'))
    };
    let keyword_before = |at: usize| {
        at.checked_sub(1)
            .filter(|&before| !is_name(before))
            .and_then(|before| word(tokens, before))
    };

    let mut places = vec![Place {
        list: starts_in_list,
        query,
        ..Default::default()
    }];
    let mut found = vec![false; tokens.len()];
    let mut at = 0;
    while at < tokens.len() {
        if !is_name(at)
            && let Some(group) = index_hint(tokens, at)
        {
            // A hint has words of its own, which end nothing.
            at = past_group(tokens, group);
            continue;
        }
        let here = places.last().copied().unwrap_or_default();
        if symbol(tokens, at, '(') {
            // A call, not a table of that name with its columns or its query.
            let named_like_one = at.checked_sub(2).is_some_and(|two| {
                matches!(
                    word(tokens, two),
                    Some("into" | "table" | "insert" | "replace" | "exists" | "ignore")
                )
            });
            let arguments = !named_like_one
                && matches!(
                    keyword_before(at),
                    Some("extract" | "substring" | "trim" | "overlay")
                );
            places.push(Place {
                // Brackets in a condition hold an expression: its commas part no tables.
                list: here.list && !here.condition,
                condition: false,
                arguments,
                ..here
            });
        } else if symbol(tokens, at, ')') {
            if places.len() > 1 {
                places.pop();
            }
        } else if let Some(place) = places.last_mut() {
            match word(tokens, at) {
                None if symbol(tokens, at, ',') => place.condition = false,
                // What opens a list is taken even where it could be a name.
                // `EXTRACT(YEAR FROM t.created)` names a column.
                Some("from") if place.arguments => {}
                Some("from" | "join" | "straight_join") => place.open(true),
                Some("into" | "table" | "tables" | "references") => place.open(false),
                Some("insert" | "replace") if !symbol(tokens, at + 1, '(') => place.open(false),
                // Not `FOR UPDATE`, `ON UPDATE` or an upsert.
                Some("update")
                    if !matches!(keyword_before(at), Some("key" | "do" | "for" | "on")) =>
                {
                    place.open(false);
                }
                // The tables of a `DELETE`, not the columns of a join.
                Some("using") if first == "delete" || !symbol(tokens, at + 1, '(') => {
                    place.open(false);
                }
                // What follows ends or suspends a list, which a name never does.
                _ if is_name(at) => {}
                // An upsert's assignments name columns. No condition can read like this.
                Some("on")
                    if word(tokens, at + 1) == Some("duplicate")
                        && word(tokens, at + 2) == Some("key")
                        && word(tokens, at + 3) == Some("update") =>
                {
                    place.list = false;
                }
                Some("using" | "on") => place.condition = place.joined,
                Some("with") => place.arguments = false,
                Some("select") => {
                    place.arguments = false;
                    place.query = true;
                    place.list &= always;
                }
                // Also a function, in the condition of a join.
                Some("values") => {
                    place.arguments = false;
                    place.list &= always || place.joined || !place.query;
                }
                // MariaDB's history of a table, which stays in the list.
                Some("for") if matches!(word(tokens, at + 1), Some("system_time" | "portion")) => {}
                // Words that are reserved, so that none can be a table's alias.
                Some(
                    "where" | "group" | "order" | "having" | "limit" | "union" | "set" | "for"
                    | "lock",
                ) => place.list &= always || !place.query,
                _ => {}
            }
        }
        let place = places.last().copied().unwrap_or_default();
        if let Some(found) = found.get_mut(at) {
            *found = always || (place.list && !place.condition);
        }
        at += 1;
    }
    found
}

/// Where the names of `WITH` queries stand, which read like calls when they list columns.
fn cte_names(tokens: &[Token]) -> HashSet<usize> {
    let mut found = HashSet::new();
    for at in 0..tokens.len() {
        if word(tokens, at) != Some("with") {
            continue;
        }
        let mut next = at + 1;
        if word(tokens, next) == Some("recursive") {
            next += 1;
        }
        while tokens.get(next).and_then(Token::name).is_some() {
            let name = next;
            next += 1;
            if symbol(tokens, next, '(') {
                next = past_group(tokens, next);
            }
            if word(tokens, next) != Some("as") {
                break;
            }
            next += 1;
            while matches!(word(tokens, next), Some("not" | "materialized")) {
                next += 1;
            }
            if !symbol(tokens, next, '(') {
                break;
            }
            found.insert(name);
            next = past_group(tokens, next);
            if !symbol(tokens, next, ',') {
                break;
            }
            next += 1;
        }
    }
    found
}

/// What a statement that reads rows also does, from the words in it.
fn hidden_writes(
    tokens: &[Token],
    dialect: SqlDialect,
) -> Result<Vec<SqlStatementKind>, SqlRefusal> {
    use SqlStatementKind::{Ddl, Delete, Insert, Update};
    let mut kinds = Vec::new();
    for at in 0..tokens.len() {
        let Some(found) = word(tokens, at) else {
            continue;
        };
        // A column named after its table.
        if at > 0 && symbol(tokens, at - 1, '.') {
            continue;
        }
        // MySQL has functions of these names.
        let call = dialect == SqlDialect::MySql && symbol(tokens, at + 1, '(');
        match found {
            "insert" if !call => kinds.push(Insert),
            "update" => kinds.push(Update),
            "delete" => kinds.push(Delete),
            "truncate" if !call => kinds.push(Delete),
            "merge" => kinds.extend([Insert, Update, Delete]),
            "into" => {
                if matches!(word(tokens, at + 1), Some("outfile" | "dumpfile")) {
                    return Err(SqlRefusal::Unreadable(
                        "writing to a file on the server is not allowed",
                    ));
                }
                let before = at.checked_sub(1).and_then(|before| word(tokens, before));
                // `SELECT INTO` makes a table.
                if !matches!(before, Some("insert" | "merge" | "replace" | "ignore")) {
                    kinds.push(Ddl);
                }
            }
            _ => {}
        }
    }
    Ok(kinds)
}

/// What can follow `DESCRIBE` when it means `EXPLAIN`.
const EXPLAINED: &[&str] = &[
    "analyze",
    "analyse",
    "format",
    "extended",
    "partitions",
    "select",
    "insert",
    "update",
    "delete",
    "replace",
    "with",
    "table",
    "values",
    "for",
];

fn is_word(token: &Token, expected: &str) -> bool {
    matches!(token, Token::Word(word, _) if word == expected)
}

/// Whether what follows the first word of a transaction statement only says how the
/// transaction goes, or names a savepoint.
fn plain_transaction(first: &str, rest: &[Token]) -> bool {
    const MODIFIERS: &[&str] = &[
        "work",
        "transaction",
        "and",
        "no",
        "chain",
        "release",
        "isolation",
        "level",
        "serializable",
        "repeatable",
        "read",
        "committed",
        "uncommitted",
        "write",
        "only",
        "not",
        "deferrable",
        "with",
        "consistent",
        "snapshot",
    ];
    let named = match first {
        "savepoint" | "release" => true,
        "commit" | "rollback" => rest
            .iter()
            .any(|token| is_word(token, "to") || is_word(token, "prepared")),
        _ => false,
    };
    if !named {
        return rest.iter().all(|token| match token {
            Token::Word(word, _) => MODIFIERS.contains(&word.as_str()),
            Token::Symbol(symbol) => *symbol == ',',
            _ => false,
        });
    }
    let before_name = ["work", "transaction", "to", "savepoint", "prepared"];
    rest.split_last().is_some_and(|(name, before)| {
        matches!(name, Token::Word(..) | Token::Name(_) | Token::Text(_))
            && before
                .iter()
                .all(|token| before_name.iter().any(|word| is_word(token, word)))
    })
}

/// Whether `CREATE` or `ALTER` may define something that runs: anything but the objects
/// known not to.
fn makes_code(rest: &[Token]) -> bool {
    const PLAIN: &[&str] = &[
        "table", "view", "index", "database", "schema", "sequence", "type", "role", "user",
        "domain",
    ];
    object_word(rest).is_none_or(|found| !PLAIN.contains(&found))
}

/// The kind of object `CREATE`, `ALTER`, `DROP` or `RENAME` is about, past what can stand
/// before it. `DEFINER` is not read past, so it counts as something that runs: MySQL's
/// `user@host` cannot be followed closely enough, and little else takes one.
fn object_word(rest: &[Token]) -> Option<&str> {
    const MODIFIERS: &[&str] = &[
        "or",
        "replace",
        "temporary",
        "temp",
        "global",
        "local",
        "unlogged",
        "unique",
        "fulltext",
        "spatial",
        "online",
        "offline",
        "ignore",
        "materialized",
        "recursive",
    ];
    let mut at = 0;
    while let Some(found) = word(rest, at) {
        match found {
            "algorithm" => at += 2 + usize::from(symbol(rest, at + 1, '=')),
            "sql" if word(rest, at + 1) == Some("security") => at += 3,
            _ if MODIFIERS.contains(&found) => at += 1,
            _ => return Some(found),
        }
    }
    None
}

/// Whether a statement changes who may do what, though it is not `GRANT` or `REVOKE`:
/// users and roles, default privileges, row security, and who owns an object.
fn changes_permissions(first: &str, rest: &[Token]) -> bool {
    if !matches!(first, "create" | "alter" | "drop" | "rename") {
        return false;
    }
    let says = |phrase: &[&str]| {
        rest.windows(phrase.len()).any(|found| {
            found
                .iter()
                .zip(phrase)
                .all(|(token, word)| is_word(token, word))
        })
    };
    match object_word(rest) {
        Some("user" | "role" | "group" | "policy") => true,
        Some("owned") => first == "drop",
        Some("default") => first == "alter",
        // Renaming a column called `owner` reads the same, and is asked for more too.
        _ => first == "alter" && (says(&["owner", "to"]) || says(&["row", "level", "security"])),
    }
}

/// Whether what follows `SHOW` asks about objects, settings or this connection. Only
/// forms known to are let through: others show the change log, replication, the engines
/// or what other connections run.
fn shows_objects_or_settings(rest: &[Token]) -> bool {
    let mut at = 0;
    while matches!(
        word(rest, at),
        Some("full" | "global" | "session" | "local" | "extended")
    ) {
        at += 1;
    }
    match word(rest, at) {
        // A user's definition holds its password hash, and so do their grants on MariaDB.
        Some("create") => word(rest, at + 1) != Some("user"),
        found => matches!(
            found,
            Some(
                "character"
                    | "charset"
                    | "collation"
                    | "columns"
                    | "count"
                    | "databases"
                    | "engines"
                    | "errors"
                    | "events"
                    | "fields"
                    | "function"
                    | "index"
                    | "indexes"
                    | "keys"
                    | "open"
                    | "plugins"
                    | "privileges"
                    | "procedure"
                    | "schemas"
                    | "status"
                    | "storage"
                    | "table"
                    | "tables"
                    | "triggers"
                    | "variables"
                    | "warnings"
            )
        ),
    }
}

/// MySQL's own schemas. What they hold is about the whole server.
const SERVER_SCHEMAS: &[&str] = &["information_schema", "mysql", "performance_schema", "sys"];

/// The tables of `information_schema` that describe objects and settings, which stay open
/// under a limit. Others, those of plugins among them, can hold queries that are running or
/// cached, and values taken from tables.
const CATALOGUE_TABLES: &[&str] = &[
    "applicable_roles",
    "character_sets",
    "check_constraints",
    "collation_character_set_applicability",
    "collations",
    "column_privileges",
    "columns",
    "columns_extensions",
    "enabled_roles",
    "engines",
    "events",
    "files",
    "geometry_columns",
    "global_status",
    "global_variables",
    "key_caches",
    "key_column_usage",
    "keywords",
    "parameters",
    "partitions",
    "plugins",
    "referential_constraints",
    "routines",
    "schema_privileges",
    "schemata",
    "schemata_extensions",
    "session_status",
    "session_variables",
    "spatial_ref_sys",
    "sql_functions",
    "st_geometry_columns",
    "st_spatial_reference_systems",
    "st_units_of_measure",
    "statistics",
    "system_variables",
    "table_constraints",
    "table_constraints_extensions",
    "table_privileges",
    "tables",
    "tables_extensions",
    "triggers",
    "user_privileges",
    "view_routine_usage",
    "view_table_usage",
    "views",
];

/// PostgreSQL's catalogue relations that describe objects and settings, or this session,
/// and the schema names a search path takes. These stay open under a limit; no other `pg_`
/// relation does.
const CATALOGUE_RELATIONS: &[&str] = &[
    "pg_aggregate",
    "pg_am",
    "pg_amop",
    "pg_amproc",
    "pg_attrdef",
    "pg_attribute",
    "pg_auth_members",
    "pg_available_extension_versions",
    "pg_available_extensions",
    "pg_cast",
    "pg_catalog",
    "pg_class",
    "pg_collation",
    "pg_constraint",
    "pg_conversion",
    "pg_cursors",
    "pg_database",
    "pg_db_role_setting",
    "pg_default_acl",
    "pg_depend",
    "pg_description",
    "pg_enum",
    "pg_event_trigger",
    "pg_extension",
    "pg_foreign_data_wrapper",
    "pg_foreign_server",
    "pg_foreign_table",
    "pg_group",
    "pg_index",
    "pg_indexes",
    "pg_inherits",
    "pg_init_privs",
    "pg_language",
    "pg_largeobject_metadata",
    "pg_matviews",
    "pg_namespace",
    "pg_opclass",
    "pg_operator",
    "pg_opfamily",
    "pg_partitioned_table",
    "pg_policies",
    "pg_policy",
    "pg_prepared_statements",
    "pg_proc",
    "pg_publication",
    "pg_publication_namespace",
    "pg_publication_rel",
    "pg_publication_tables",
    "pg_range",
    "pg_rewrite",
    "pg_roles",
    "pg_rules",
    "pg_seclabel",
    "pg_seclabels",
    "pg_sequence",
    "pg_sequences",
    "pg_settings",
    "pg_shdepend",
    "pg_shdescription",
    "pg_shseclabel",
    "pg_statistic_ext",
    "pg_tables",
    "pg_tablespace",
    "pg_temp",
    "pg_timezone_abbrevs",
    "pg_timezone_names",
    "pg_transform",
    "pg_trigger",
    "pg_ts_config",
    "pg_ts_config_map",
    "pg_ts_dict",
    "pg_ts_parser",
    "pg_ts_template",
    "pg_type",
    "pg_user",
    "pg_views",
];

/// PostgreSQL relations and functions that show what other sessions run, values from tables
/// kept as statistics, or stored passwords. Refused wherever they are named, so that a
/// function is too when any function is allowed.
const SERVER_DATA: &[&str] = &[
    "_pg_user_mappings",
    "pg_authid",
    "pg_get_replication_slots",
    "pg_largeobject",
    "pg_lock_status",
    "pg_locks",
    "pg_prepared_xact",
    "pg_prepared_xacts",
    "pg_shadow",
    "pg_show_all_file_settings",
    "pg_stat_activity",
    "pg_stat_replication",
    "pg_stat_statements",
    "pg_statistic",
    "pg_statistic_ext_data",
    "pg_stats",
    "pg_stats_ext",
    "pg_stats_ext_exprs",
    "pg_subscription",
    "pg_user_mapping",
    "pg_user_mappings",
    "user_mapping_options",
];

/// Whether a PostgreSQL name is that of server data, the functions behind the statistics
/// views included.
fn shows_server_data(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("pg_stat_get_") || SERVER_DATA.contains(&name.as_str())
}

/// Whether a PostgreSQL relation, written after this schema if after any, is one of the
/// server's that is not known to be open.
fn closed_relation(schema: Option<&str>, relation: &str) -> bool {
    let relation = relation.to_ascii_lowercase();
    let of_server = schema.is_none_or(|schema| {
        let schema = schema.to_ascii_lowercase();
        schema == "information_schema" || schema.starts_with("pg_")
    });
    of_server
        && (relation.starts_with("pg_") || relation.starts_with("_pg_"))
        && !CATALOGUE_RELATIONS.contains(&relation.as_str())
}

/// Which of MySQL's own schemas a name stands for. Letters the server might read as ASCII
/// ones count as those, the dot that lower-casing `İ` leaves behind included.
fn server_schema(name: &str) -> Option<&'static str> {
    let folded = name
        .chars()
        .filter(|&c| c != '\u{307}')
        .map(|c| match c {
            '\u{130}' | '\u{131}' => 'i',
            '\u{17f}' => 's',
            '\u{212a}' => 'k',
            other => other.to_ascii_lowercase(),
        })
        .collect::<String>();
    SERVER_SCHEMAS
        .iter()
        .copied()
        .find(|schema| *schema == folded)
}

/// What follows `EXPLAIN` and its options.
fn explained(mut tokens: &[Token]) -> &[Token] {
    const OPTIONS: &[&str] = &[
        "analyze",
        "analyse",
        "verbose",
        "costs",
        "settings",
        "buffers",
        "wal",
        "timing",
        "summary",
        "memory",
        "format",
        "generic_plan",
        "serialize",
        "extended",
        "partitions",
    ];
    if symbol(tokens, 0, '(') && word(tokens, 1).is_some_and(|word| OPTIONS.contains(&word)) {
        let end = past_group(tokens, 0);
        tokens = tokens.get(end..).unwrap_or_default();
    }
    while word(tokens, 0).is_some_and(|word| OPTIONS.contains(&word)) || symbol(tokens, 0, '=') {
        let skip = if symbol(tokens, 0, '=') { 2 } else { 1 };
        tokens = tokens.get(skip..).unwrap_or_default();
    }
    tokens
}

/// `SET NAMES utf8mb4` and the like, which clients send unasked and which change nothing.
fn keeps_encoding(tokens: &[Token]) -> bool {
    let words = tokens
        .iter()
        .filter(|token| **token != Token::Symbol('='))
        .map(|token| match token {
            Token::Word(word, _) | Token::Name(word) | Token::Text(word) => {
                Some(word.to_lowercase())
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    let words = words
        .iter()
        .map(String::as_str)
        .filter(|word| !matches!(*word, "session" | "local" | "to"))
        .collect::<Vec<_>>();
    match words.as_slice() {
        [
            "set",
            "names" | "client_encoding",
            "utf8" | "utf-8" | "utf8mb4" | "unicode",
        ] => true,
        ["set", "names", "utf8mb4", "collate", collation] => collation.starts_with("utf8mb4_"),
        _ => false,
    }
}

/// Settings that decide how the server reads a query or who runs it.
const PINNED_SETTINGS: &[&str] = &[
    "role",
    "authorization",
    "session_authorization",
    "client_encoding",
    "names",
    "character",
    "charset",
    "character_set_client",
    "character_set_connection",
    "collation_connection",
    "standard_conforming_strings",
    "backslash_quote",
    "sql_mode",
    "global",
    "persist",
    "persist_only",
    "password",
    "default_role",
];
const READ_ONLY_SETTINGS: &[&str] = &[
    "write",
    "transaction_read_only",
    "default_transaction_read_only",
    "tx_read_only",
    "read_only",
    "super_read_only",
];

/// Functions that act beyond the transaction, so a read-only one does not hold them.
const ACTS_OUTSIDE: &[&str] = &[
    "dblink",
    "dblink_exec",
    "dblink_connect",
    "dblink_connect_u",
    "dblink_send_query",
    "lo_import",
    "lo_export",
    "lo_create",
    "lo_creat",
    "lo_unlink",
    "pg_terminate_backend",
    "pg_cancel_backend",
    "pg_reload_conf",
    "pg_rotate_logfile",
    "pg_switch_wal",
    "pg_promote",
    "pg_create_restore_point",
    "pg_logical_emit_message",
    "pg_notify",
    "nextval",
    "setval",
    "load_file",
    "sys_exec",
    "sys_eval",
    "get_lock",
];

/// Words that are followed by a bracket without being a function.
const KEYWORDS: &[&str] = &[
    "all",
    "analyze",
    "against",
    "and",
    "any",
    "array",
    "as",
    "between",
    "bigint",
    "binary",
    "bit",
    "by",
    "case",
    "cast",
    "char",
    "character",
    "check",
    "conflict",
    "constraint",
    "copy",
    "cross",
    "cube",
    "datetime",
    "decimal",
    "default",
    "distinct",
    "double",
    "else",
    "enum",
    "except",
    "exists",
    "explain",
    "filter",
    "float",
    "for",
    "force_not_null",
    "force_null",
    "force_quote",
    "foreign",
    "from",
    "full",
    "group",
    "grouping",
    "having",
    "identity",
    "if",
    "ilike",
    "in",
    "include",
    "inner",
    "int",
    "integer",
    "intersect",
    "interval",
    "into",
    "is",
    "join",
    "key",
    "language",
    "lateral",
    "left",
    "like",
    "limit",
    "match",
    "materialized",
    "mediumint",
    "natural",
    "not",
    "numeric",
    "of",
    "offset",
    "on",
    "only",
    "operator",
    "options",
    "or",
    "order",
    "outer",
    "over",
    "partition",
    "precision",
    "primary",
    "range",
    "recursive",
    "references",
    "returning",
    "returns",
    "right",
    "rollup",
    "row",
    "rows",
    "select",
    "set",
    "sets",
    "smallint",
    "some",
    "table",
    "tablesample",
    "then",
    "time",
    "timestamp",
    "timestamptz",
    "tinyint",
    "to",
    "union",
    "unique",
    "using",
    "vacuum",
    "values",
    "varbinary",
    "varchar",
    "varying",
    "vector",
    "when",
    "where",
    "window",
    "with",
    "within",
];

/// Functions that compute and do nothing else.
const SAFE_FUNCTIONS: &[&str] = &[
    "abs",
    "acos",
    "adddate",
    "addtime",
    "age",
    "any_value",
    "array_agg",
    "array_append",
    "array_cat",
    "array_length",
    "array_position",
    "array_prepend",
    "array_remove",
    "array_to_string",
    "ascii",
    "asin",
    "atan",
    "atan2",
    "avg",
    "bernoulli",
    "bin",
    "bit_and",
    "bit_length",
    "bit_or",
    "bool_and",
    "bool_or",
    "btrim",
    "cardinality",
    "cast",
    "cbrt",
    "ceil",
    "ceiling",
    "char",
    "char_length",
    "character_length",
    "chr",
    "clock_timestamp",
    "coalesce",
    "col_description",
    "concat",
    "concat_ws",
    "connection_id",
    "conv",
    "convert",
    "corr",
    "cos",
    "count",
    "covar_pop",
    "covar_samp",
    "crc32",
    "cume_dist",
    "curdate",
    "current_database",
    "current_date",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "curtime",
    "database",
    "date",
    "date_add",
    "date_format",
    "date_part",
    "date_sub",
    "date_trunc",
    "datediff",
    "day",
    "dayname",
    "dayofmonth",
    "dayofweek",
    "dayofyear",
    "decode",
    "degrees",
    "dense_rank",
    "div",
    "elt",
    "encode",
    "every",
    "exp",
    "extract",
    "field",
    "find_in_set",
    "first_value",
    "floor",
    "format",
    "format_type",
    "found_rows",
    "from_base64",
    "from_days",
    "from_unixtime",
    "generate_series",
    "generate_subscripts",
    "greatest",
    "group_concat",
    "has_schema_privilege",
    "has_table_privilege",
    "hex",
    "hour",
    "if",
    "ifnull",
    "initcap",
    "insert",
    "instr",
    "isnull",
    "json_agg",
    "json_array",
    "json_array_elements",
    "json_array_elements_text",
    "json_array_length",
    "json_arrayagg",
    "json_build_array",
    "json_build_object",
    "json_contains",
    "json_contains_path",
    "json_each",
    "json_each_text",
    "json_extract",
    "json_extract_path",
    "json_extract_path_text",
    "json_keys",
    "json_length",
    "json_object",
    "json_object_agg",
    "json_object_keys",
    "json_objectagg",
    "json_search",
    "json_to_record",
    "json_type",
    "json_typeof",
    "json_unquote",
    "json_valid",
    "jsonb_agg",
    "jsonb_array_elements",
    "jsonb_array_elements_text",
    "jsonb_array_length",
    "jsonb_build_array",
    "jsonb_build_object",
    "jsonb_each",
    "jsonb_each_text",
    "jsonb_extract_path",
    "jsonb_extract_path_text",
    "jsonb_object_agg",
    "jsonb_object_keys",
    "jsonb_pretty",
    "jsonb_set",
    "jsonb_strip_nulls",
    "jsonb_to_record",
    "jsonb_typeof",
    "justify_days",
    "justify_hours",
    "lag",
    "last_day",
    "last_insert_id",
    "last_value",
    "lcase",
    "lead",
    "least",
    "left",
    "length",
    "ln",
    "localtime",
    "localtimestamp",
    "locate",
    "log",
    "log10",
    "log2",
    "lower",
    "lpad",
    "ltrim",
    "make_date",
    "make_interval",
    "make_timestamp",
    "make_timestamptz",
    "max",
    "md5",
    "mid",
    "min",
    "minute",
    "mod",
    "mode",
    "month",
    "monthname",
    "now",
    "nth_value",
    "ntile",
    "nullif",
    "obj_description",
    "oct",
    "octet_length",
    "percent_rank",
    "percentile_cont",
    "percentile_disc",
    "pg_database_size",
    "pg_get_constraintdef",
    "pg_get_expr",
    "pg_get_indexdef",
    "pg_get_userbyid",
    "pg_get_viewdef",
    "pg_relation_size",
    "pg_size_pretty",
    "pg_table_is_visible",
    "pg_total_relation_size",
    "pg_typeof",
    "pi",
    "position",
    "pow",
    "power",
    "quarter",
    "quote_ident",
    "quote_literal",
    "radians",
    "rand",
    "random",
    "rank",
    "regexp_like",
    "regexp_match",
    "regexp_matches",
    "regexp_replace",
    "regexp_split_to_array",
    "regexp_split_to_table",
    "repeat",
    "replace",
    "reverse",
    "right",
    "round",
    "row_count",
    "row_number",
    "row_to_json",
    "rpad",
    "rtrim",
    "schema",
    "sec_to_time",
    "second",
    "session_user",
    "sha1",
    "sha2",
    "sign",
    "sin",
    "space",
    "split_part",
    "sqrt",
    "starts_with",
    "statement_timestamp",
    "stddev",
    "stddev_pop",
    "stddev_samp",
    "str_to_date",
    "strcmp",
    "string_agg",
    "string_to_array",
    "strpos",
    "subdate",
    "substr",
    "substring",
    "substring_index",
    "subtime",
    "sum",
    "system",
    "tan",
    "time",
    "time_to_sec",
    "timediff",
    "timestampadd",
    "timestampdiff",
    "to_base64",
    "to_char",
    "to_date",
    "to_days",
    "to_hex",
    "to_json",
    "to_jsonb",
    "to_number",
    "to_timestamp",
    "transaction_timestamp",
    "translate",
    "trim",
    "trunc",
    "truncate",
    "ucase",
    "unhex",
    "unix_timestamp",
    "unnest",
    "upper",
    "user",
    "utc_date",
    "utc_time",
    "utc_timestamp",
    "uuid",
    "var_pop",
    "var_samp",
    "variance",
    "version",
    "week",
    "weekday",
    "weekofyear",
    "width_bucket",
    "year",
    "yearweek",
];

impl DatabaseControlRules {
    /// Whether `sql`, one query of one or more statements, may be sent to the server.
    pub fn check(&self, sql: &str, dialect: SqlDialect) -> Result<(), SqlRefusal> {
        if sql.len() > MAX_SQL_LENGTH {
            return Err(SqlRefusal::Unreadable("it is too long"));
        }
        let tokens = Lexer {
            chars: sql.chars().collect(),
            at: 0,
            dialect,
        }
        .tokens()?;
        statements(&tokens)?
            .into_iter()
            .try_for_each(|statement| self.check_statement(statement, dialect, false))
    }

    pub fn allows_database(&self, name: &str) -> bool {
        self.databases.is_empty() || self.databases.iter().any(|allowed| allowed == name)
    }

    /// Whether a connection may make `name` its database. On MySQL one whose every table
    /// is denied is refused too: names written without it would reach them. The catalogue
    /// need not be listed as a database, but a deny entry for it counts.
    pub fn allows_selecting(&self, name: &str, dialect: SqlDialect) -> bool {
        let mysql = dialect == SqlDialect::MySql;
        let wholly_denied = mysql
            && self.tables.deny.iter().any(|entry| {
                entry.split_once('.').is_some_and(|(database, table)| {
                    table == "*" && database.to_lowercase() == name.to_lowercase()
                })
            });
        self.allows_database(name)
            && !wholly_denied
            // Or names written without it would reach the server's own tables.
            && !(mysql && self.closes_schema(name))
    }

    fn require(&self, kinds: &[SqlStatementKind]) -> Result<(), SqlRefusal> {
        for &kind in kinds {
            if self.read_only && kind.writes() {
                return Err(SqlRefusal::ReadOnly);
            }
            if !self.statements.contains(&kind) {
                return Err(SqlRefusal::Kind(kind));
            }
        }
        Ok(())
    }

    fn check_statement(
        &self,
        tokens: &[Token],
        dialect: SqlDialect,
        nested: bool,
    ) -> Result<(), SqlRefusal> {
        use SqlStatementKind as Kind;

        let pg = dialect == SqlDialect::Postgres;
        let start = tokens
            .iter()
            .position(|token| *token != Token::Symbol('('))
            .unwrap_or(tokens.len());
        let Some(first) = word(tokens, start) else {
            return Err(SqlRefusal::Unreadable("it does not start with a statement"));
        };
        let rest = tokens.get(start + 1..).unwrap_or_default();
        let nothing_within = SqlRefusal::Unreadable("a statement is wrapped too often");
        let kinds: &[Kind] = match first {
            "select" | "values" | "table" | "with" | "declare" | "fetch" | "move" | "close" => {
                &[Kind::Select]
            }
            "insert" => &[Kind::Insert],
            "replace" if !pg => &[Kind::Insert, Kind::Delete],
            "update" => &[Kind::Update],
            "delete" => &[Kind::Delete],
            "merge" => &[Kind::Insert, Kind::Update, Kind::Delete],
            "truncate" => &[Kind::Delete, Kind::Ddl],
            "create" | "alter" | "drop" | "rename" | "comment" => &[Kind::Ddl],
            "grant" | "revoke" => &[Kind::Grant],
            // Anything more could be a block of statements: MariaDB's `BEGIN NOT ATOMIC`.
            "begin" | "start" | "commit" | "rollback" | "end" | "abort" | "savepoint"
            | "release"
                if plain_transaction(first, rest) =>
            {
                &[Kind::Transaction]
            }
            "prepare" if pg && word(rest, 0) == Some("transaction") => &[Kind::Transaction],
            "prepare" if pg => {
                let body = (0..rest.len())
                    .find(|&at| word(rest, at) == Some("as"))
                    .ok_or(SqlRefusal::Unreadable("PREPARE has no statement"))?;
                if nested {
                    return Err(nothing_within);
                }
                let body = rest.get(body + 1..).unwrap_or_default();
                return self.check_statement(body, dialect, true);
            }
            // Only runs what was checked when it was prepared.
            "execute" | "deallocate" if pg => &[],
            "set" | "reset" | "discard" | "listen" | "unlisten" | "notify" => &[Kind::Session],
            "use" if !pg => &[Kind::Session],
            "show" => &[Kind::Show],
            // `DESCRIBE` also stands for `EXPLAIN`, which can run what follows.
            "describe" | "desc" if !pg => {
                let table = match rest.first() {
                    Some(Token::Name(_)) => true,
                    Some(Token::Word(word, _)) => !EXPLAINED.contains(&word.as_str()),
                    _ => false,
                };
                if !table {
                    self.require(&[Kind::Explain])?;
                    if nested {
                        return Err(nothing_within);
                    }
                    return self.check_statement(explained(rest), dialect, true);
                }
                &[Kind::Show]
            }
            // MariaDB runs the statement that follows `ANALYZE`.
            "analyze" if !pg && !rest.iter().take(2).any(|token| is_word(token, "table")) => {
                return Err(SqlRefusal::Unreadable(
                    "ANALYZE of a statement is not allowed",
                ));
            }
            "explain" => {
                self.require(&[Kind::Explain])?;
                if nested {
                    return Err(nothing_within);
                }
                return self.check_statement(explained(rest), dialect, true);
            }
            "call" | "do" => &[Kind::Call],
            "vacuum" | "analyze" | "reindex" | "cluster" | "refresh" | "optimize" | "repair"
            | "lock" | "unlock" | "checkpoint" => &[Kind::Maintenance],
            "copy" if pg => self.copy_kinds(rest)?,
            other => return Err(SqlRefusal::Statement(other.chars().take(32).collect())),
        };
        self.require(kinds)?;
        if matches!(
            first,
            "select" | "values" | "table" | "with" | "declare" | "copy"
        ) {
            self.require(&hidden_writes(tokens, dialect)?)?;
        }
        // An upsert changes rows that are there.
        let upsert = (0..tokens.len()).any(|at| {
            matches!(word(tokens, at), Some("do" | "key")) && word(tokens, at + 1) == Some("update")
        });
        if matches!(first, "insert" | "replace") && upsert {
            self.require(&[Kind::Update])?;
        }
        // MariaDB's `SET STATEMENT ... FOR` runs a statement.
        if !pg && first == "set" && has_word(tokens, &["statement", "for"]) {
            return Err(SqlRefusal::Unreadable(
                "SET STATEMENT and SET ... FOR are not allowed",
            ));
        }
        if first == "set" && has_word(tokens, &["select"]) {
            self.require(&[Kind::Select])?;
        }
        // Routines, triggers and events run code of their own.
        if matches!(first, "create" | "alter") && makes_code(rest) {
            self.require(&[Kind::Call])?;
        }
        if changes_permissions(first, rest) {
            self.require(&[Kind::Grant])?;
        }
        let object = object_word(rest);
        if pg {
            // Settings kept for later sessions: `SET GLOBAL` and the like by other names.
            if first == "alter"
                && (object == Some("system")
                    || (matches!(object, Some("database" | "role" | "user"))
                        && has_word(rest, &["set", "reset"])))
            {
                return Err(SqlRefusal::Setting(format!(
                    "alter {}",
                    object.unwrap_or_default()
                )));
            }
            // It takes whole statements here, grants and triggers too.
            if first == "create" && object == Some("schema") && has_word(rest, &["create", "grant"])
            {
                return Err(SqlRefusal::Unreadable(
                    "CREATE SCHEMA cannot hold other statements",
                ));
            }
            // `CREATE TABLE ... AS WITH` can change rows in passing.
            if first == "create" && !cte_names(tokens).is_empty() {
                self.require(&hidden_writes(tokens, dialect)?)?;
            }
        }
        if matches!(first, "set" | "reset") {
            self.check_setting(tokens)?;
        }
        // Updating this view sets settings, the pinned ones included.
        if pg
            && has_word(tokens, &["update"])
            && tokens
                .iter()
                .filter_map(Token::name)
                .any(|name| name.eq_ignore_ascii_case("pg_settings"))
        {
            return Err(SqlRefusal::Setting("pg_settings".to_owned()));
        }
        if self.read_only && matches!(first, "begin" | "start") && has_word(tokens, &["write"]) {
            return Err(SqlRefusal::ReadOnly);
        }
        if pg {
            self.check_server_views(tokens)?;
        } else {
            if first == "use"
                && let Some(name) = rest.first().and_then(Token::written)
                && !self.allows_selecting(name, dialect)
            {
                return Err(SqlRefusal::Database(name.to_owned()));
            }
            self.check_databases(tokens, first)?;
            self.check_server_wide(tokens, first, rest)?;
        }
        self.check_functions(tokens, first)?;
        self.check_tables(tokens)
    }

    /// PostgreSQL `COPY`, only ever to or from the client.
    fn copy_kinds(&self, tokens: &[Token]) -> Result<&'static [SqlStatementKind], SqlRefusal> {
        let mut depth = 0usize;
        for at in 0..tokens.len() {
            if symbol(tokens, at, '(') {
                depth += 1;
            } else if symbol(tokens, at, ')') {
                depth = depth.saturating_sub(1);
            }
            let out = match word(tokens, at) {
                Some("to") if depth == 0 => true,
                Some("from") if depth == 0 => false,
                _ => continue,
            };
            // Anything else is a file or a program on the server.
            if word(tokens, at + 1) != Some(if out { "stdout" } else { "stdin" }) {
                return Err(SqlRefusal::Copy);
            }
            let permitted = match self.copy {
                SqlCopyMode::Both => true,
                SqlCopyMode::Out => out,
                SqlCopyMode::In => !out,
                SqlCopyMode::Deny => false,
            };
            if !permitted {
                return Err(SqlRefusal::Copy);
            }
            return Ok(if out {
                &[SqlStatementKind::Select]
            } else {
                &[SqlStatementKind::Insert]
            });
        }
        Err(SqlRefusal::Unreadable("COPY has no direction"))
    }

    fn check_setting(&self, tokens: &[Token]) -> Result<(), SqlRefusal> {
        if keeps_encoding(tokens) {
            return Ok(());
        }
        for name in tokens.iter().filter_map(Token::name) {
            let name = name.to_lowercase();
            let name = name.as_str();
            if PINNED_SETTINGS.contains(&name)
                || (self.read_only && READ_ONLY_SETTINGS.contains(&name))
                || (!self.tables.deny.is_empty() && matches!(name, "search_path" | "schema"))
            {
                return Err(SqlRefusal::Setting(name.to_owned()));
            }
        }
        Ok(())
    }

    /// MySQL reaches other databases by naming them.
    fn check_databases(&self, tokens: &[Token], first: &str) -> Result<(), SqlRefusal> {
        if self.databases.is_empty() {
            return Ok(());
        }
        let named = |name: &str| {
            if name.eq_ignore_ascii_case("information_schema") || self.allows_database(name) {
                Ok(())
            } else {
                Err(SqlRefusal::Database(name.to_owned()))
            }
        };
        // Databases are told apart by case, so names are compared as written.
        let name_at = |at: usize| tokens.get(at).and_then(Token::written);
        if first == "use"
            && let Some(name) = name_at(1)
        {
            named(name)?;
        }
        for at in 0..tokens.len() {
            if !matches!(word(tokens, at), Some("database" | "schema")) {
                continue;
            }
            let mut next = at + 1;
            while matches!(word(tokens, next), Some("if" | "not" | "exists")) {
                next += 1;
            }
            if let Some(name) = name_at(next) {
                named(name)?;
            }
        }
        // Every dotted name that can reach a database: a table, a function, or a column
        // written with its database.
        let tables = table_positions(tokens);
        let mut at = 0;
        while at < tokens.len() {
            let (chain, next) = chain_at(tokens, at);
            if chain.is_empty() {
                at += 1;
                continue;
            }
            let variable = at > 0 && symbol(tokens, at - 1, '@');
            let table = tables.get(at).copied().unwrap_or(true);
            let wildcard = symbol(tokens, next, '*') && symbol(tokens, next.saturating_sub(1), '.');
            // `NEXT VALUE FOR db.s`, `NEXTVAL(db.s)` and the like name an object too.
            let sequence = at.checked_sub(2).is_some_and(|two| {
                (word(tokens, two) == Some("value") && word(tokens, two + 1) == Some("for"))
                    || (symbol(tokens, two + 1, '(')
                        && tokens.get(two).and_then(Token::name).is_some_and(|name| {
                            ["nextval", "lastval", "setval"]
                                .iter()
                                .any(|function| name.eq_ignore_ascii_case(function))
                        }))
            });
            let database = match chain.len() {
                3.. => name_at(at),
                2 if table || sequence || symbol(tokens, next, '(') => name_at(at),
                1 if wildcard && table => name_at(at),
                _ => None,
            };
            if let Some(database) = database.filter(|_| !variable) {
                named(database)?;
            }
            at = next;
        }
        if first == "show" {
            let lists = has_word(tokens, &["tables", "triggers", "events", "status", "open"]);
            let mut seen = 0;
            for at in 0..tokens.len() {
                if !matches!(word(tokens, at), Some("from" | "in")) {
                    continue;
                }
                let (chain, _) = chain_at(tokens, at + 1);
                if let Some(name) = name_at(at + 1)
                    // `SHOW COLUMNS FROM table FROM database`
                    && (chain.len() > 1 || lists || seen > 0)
                {
                    named(name)?;
                }
                seen += 1;
            }
        }
        Ok(())
    }

    /// Whether only some databases or tables are open.
    fn limited(&self) -> bool {
        !self.databases.is_empty() || !self.tables.deny.is_empty()
    }

    /// Under a list of databases or denied tables, neither of which can narrow them:
    /// statements and tables that show the server's own data.
    fn check_server_wide(
        &self,
        tokens: &[Token],
        first: &str,
        rest: &[Token],
    ) -> Result<(), SqlRefusal> {
        if !self.limited() {
            return Ok(());
        }
        if first == "show" && !shows_objects_or_settings(rest) {
            return Err(SqlRefusal::ServerWide);
        }
        let tables = table_positions(tokens);
        let mut at = 0;
        while at < tokens.len() {
            let (chain, next) = chain_at(tokens, at);
            if let [schema, name, ..] = chain.as_slice() {
                let closed = if server_schema(schema) == Some("information_schema") {
                    // Wherever it stands, listed or not: only the tables that describe
                    // objects.
                    !CATALOGUE_TABLES
                        .iter()
                        .any(|open| name.eq_ignore_ascii_case(open))
                } else {
                    (tables.get(at).copied().unwrap_or(true) || symbol(tokens, next, '('))
                        && self.closes_schema(schema)
                };
                if closed {
                    return Err(SqlRefusal::ServerWide);
                }
            }
            at = next.max(at + 1);
        }
        Ok(())
    }

    /// The PostgreSQL side of the same. Every client reads its catalogue, so the relations
    /// that describe objects stay open. Where a name stands is not asked: any that could be
    /// one of the server's counts, unless a bracket follows it, which makes it a function
    /// for the function rules to decide on. A column or alias that starts with `pg_` is
    /// refused too, unless its table is written before it.
    fn check_server_views(&self, tokens: &[Token]) -> Result<(), SqlRefusal> {
        if !self.limited() {
            return Ok(());
        }
        if tokens.iter().filter_map(Token::name).any(shows_server_data) {
            return Err(SqlRefusal::ServerWide);
        }
        let mut at = 0;
        while at < tokens.len() {
            let (chain, next) = chain_at(tokens, at);
            // The table of a `COPY` is followed by its columns.
            let copied = matches!(
                at.checked_sub(1).and_then(|before| word(tokens, before)),
                Some("copy" | "binary")
            );
            if let Some((relation, qualifiers)) = chain.split_last()
                && (copied || !symbol(tokens, next, '('))
                && closed_relation(qualifiers.last().copied(), relation)
            {
                return Err(SqlRefusal::ServerWide);
            }
            at = next.max(at + 1);
        }
        Ok(())
    }

    /// Under a limit, MySQL's own schemas are closed: `information_schema` always, so that
    /// it is never selected and no name written without it reaches its other tables, and
    /// the rest unless the list of databases names them.
    fn closes_schema(&self, name: &str) -> bool {
        self.limited()
            && server_schema(name).is_some_and(|schema| {
                schema == "information_schema"
                    || !self
                        .databases
                        .iter()
                        .any(|listed| listed.eq_ignore_ascii_case(name))
            })
    }

    fn check_functions(&self, tokens: &[Token], first: &str) -> Result<(), SqlRefusal> {
        let ddl = matches!(
            first,
            "create" | "alter" | "drop" | "grant" | "revoke" | "comment"
        );
        let index = first == "create" && (1..4).any(|at| word(tokens, at) == Some("index"));
        // MariaDB's `NEXT VALUE FOR s` is `nextval(s)` written without a call.
        let next_value = (0..tokens.len()).any(|at| {
            word(tokens, at) == Some("next")
                && word(tokens, at + 1) == Some("value")
                && word(tokens, at + 2) == Some("for")
        });
        let may_advance = !self.read_only
            && (self.functions.mode == SqlFunctionMode::Any
                || self
                    .functions
                    .extra
                    .iter()
                    .any(|extra| extra.eq_ignore_ascii_case("nextval")));
        if next_value && !may_advance {
            return Err(SqlRefusal::Function("nextval".to_owned()));
        }
        let ctes = cte_names(tokens);
        for (at, token) in tokens.iter().enumerate() {
            let Some(name) = token.name() else {
                continue;
            };
            if !symbol(tokens, at + 1, '(') {
                continue;
            }
            let lower = name.to_lowercase();
            if lower == "set_config" || (self.read_only && ACTS_OUTSIDE.contains(&lower.as_str())) {
                return Err(SqlRefusal::Function(lower));
            }
            if self.functions.mode == SqlFunctionMode::Any {
                continue;
            }
            // The whole name, and what stands before it.
            let mut start = at;
            let mut chain = vec![name];
            while start >= 2
                && symbol(tokens, start - 1, '.')
                && let Some(part) = tokens.get(start - 2).and_then(Token::name)
            {
                chain.insert(0, part);
                start -= 2;
            }
            let keyword =
                chain.len() == 1 && matches!(token, Token::Word(..)) && KEYWORDS.contains(&name);
            if keyword || ctes.contains(&at) {
                continue;
            }
            let before = start.checked_sub(1).and_then(|before| word(tokens, before));
            let names_something_else = matches!(
                before,
                Some("into" | "table" | "references" | "copy" | "as" | "call")
            ) || (start >= 2
                && symbol(tokens, start - 1, ':')
                && symbol(tokens, start - 2, ':'))
                || (ddl
                    && matches!(
                        before,
                        Some("exists" | "view" | "function" | "procedure" | "key" | "index")
                    ))
                || (index && matches!(before, Some("on" | "using")));
            if names_something_else {
                continue;
            }
            if let ["pg_catalog", function] = chain.as_slice() {
                chain = vec![*function];
            }
            let full = chain.join(".");
            let safe = chain.len() == 1 && SAFE_FUNCTIONS.contains(&full.as_str());
            if !safe
                && !self
                    .functions
                    .extra
                    .iter()
                    .any(|extra| extra.to_lowercase() == full)
            {
                return Err(SqlRefusal::Function(full));
            }
        }
        Ok(())
    }

    fn check_tables(&self, tokens: &[Token]) -> Result<(), SqlRefusal> {
        if self.tables.deny.is_empty() {
            return Ok(());
        }
        let mut at = 0;
        while at < tokens.len() {
            let (chain, next) = chain_at(tokens, at);
            if chain.is_empty() {
                at += 1;
                continue;
            }
            // `SHOW TABLES FROM database` names a database on its own.
            let listed = word(tokens, 0) == Some("show")
                && at
                    .checked_sub(1)
                    .is_some_and(|before| matches!(word(tokens, before), Some("from" | "in")));
            at = next;
            let chain = chain.iter().map(|p| p.to_lowercase()).collect::<Vec<_>>();
            for entry in &self.tables.deny {
                let denied = entry.to_lowercase();
                let hit = match denied.split_once('.') {
                    Some((schema, "*")) => {
                        (chain.len() > 1 || listed)
                            && chain.iter().any(|part| part.as_str() == schema)
                    }
                    // Unqualified, the server may resolve it to the denied one.
                    Some((schema, table)) => {
                        chain.first().is_some_and(|part| part.as_str() == table)
                            || chain.windows(2).any(|pair| {
                                matches!(pair, [s, t] if s.as_str() == schema && t.as_str() == table)
                            })
                    }
                    None => chain.iter().any(|part| *part == denied),
                };
                if hit {
                    return Err(SqlRefusal::Table(entry.clone()));
                }
            }
        }
        Ok(())
    }

    /// Rules as stored; `None` if this server cannot read them, and then nothing is allowed.
    pub fn from_stored(value: serde_json::Value) -> Option<Self> {
        serde_json::from_value::<Self>(value)
            .ok()
            .filter(|rules| rules.version == DATABASE_RULES_VERSION)
    }

    /// Whether the rules can be saved; the error says what to change.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != DATABASE_RULES_VERSION {
            return Err(format!(
                "Rules version {} is not supported. Use version {DATABASE_RULES_VERSION}.",
                self.version
            ));
        }
        for list in [&self.databases, &self.functions.extra, &self.tables.deny] {
            if list.len() > MAX_LIST
                || list.iter().any(|entry| {
                    entry.is_empty()
                        || entry.len() > MAX_LIST_ENTRY
                        || entry.chars().any(|c| c.is_whitespace() || c.is_control())
                })
            {
                return Err(format!(
                    "Give at most {MAX_LIST} names, each without spaces and up to \
                     {MAX_LIST_ENTRY} characters."
                ));
            }
        }
        if self.read_only {
            if let Some(kind) = self.statements.iter().find(|kind| kind.writes()) {
                return Err(format!(
                    "Read-only leaves no room for {} statements: remove one of the two.",
                    kind.as_str()
                ));
            }
            if matches!(self.copy, SqlCopyMode::In | SqlCopyMode::Both) {
                return Err("Read-only cannot copy rows into the database.".into());
            }
        }
        Ok(())
    }

    /// The rules in words.
    pub fn describe(&self) -> String {
        let statements = if self.statements.is_empty() {
            "none".to_owned()
        } else {
            self.statements
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "{}statements: {statements}; databases: {}; functions: {}; denied tables: {}; \
             COPY: {}",
            if self.read_only { "read-only; " } else { "" },
            if self.databases.is_empty() {
                "any".to_owned()
            } else {
                self.databases.len().to_string()
            },
            match self.functions.mode {
                SqlFunctionMode::Any => "any",
                SqlFunctionMode::SafeList => "safe list",
            },
            self.tables.deny.len(),
            match self.copy {
                SqlCopyMode::Deny => "refused",
                SqlCopyMode::Out => "out",
                SqlCopyMode::In => "in",
                SqlCopyMode::Both => "in and out",
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use SqlDialect::{MySql, Postgres};
    use SqlStatementKind::{
        Call, Ddl, Delete, Explain, Grant, Insert, Maintenance, Select, Session, Show, Transaction,
        Update,
    };

    use super::*;

    fn reading() -> DatabaseControlRules {
        DatabaseControlRules {
            read_only: true,
            statements: vec![Select, Show, Explain, Transaction, Session],
            ..Default::default()
        }
    }

    #[test]
    fn reading_is_allowed() {
        for sql in [
            "",
            "select * from t where a = 'x; delete from t'",
            "SELECT count(*), max(length(name)) FROM app.users -- drop table x",
            "with x(a) as (select 1) select a from x",
            "begin; select 1; commit",
            "explain (analyze, buffers) select 1",
            "select id::varchar(10), cast(a as numeric(4, 2)) from t",
            "set statement_timeout = 5000",
            "set client_encoding to 'UTF8'",
            "select * from t where id in (select id from u) and exists (select 1)",
            "select $$ delete from t $$",
        ] {
            assert_eq!(reading().check(sql, Postgres), Ok(()), "{sql}");
        }
    }

    #[test]
    fn writing_is_refused_however_it_is_wrapped() {
        for sql in [
            "delete from t",
            "with d as (delete from t returning *) select * from d",
            "select * into new_table from t",
            "select * from t for update",
            "explain analyze delete from t",
            "prepare p as delete from t",
            "select 1; drop table t",
            "select pg_terminate_backend(1)",
            "select set_config('default_transaction_read_only', 'off', false)",
            "set default_transaction_read_only = off",
            "set session characteristics as transaction read write",
            "set role admin",
            "begin read write",
            "do $$ begin delete from t; end $$",
            "select * from dblink('x', 'y') as (a int)",
            "select myschema.count(1)",
            "select \"Count\"(1)",
            "copy t to program 'id'",
            "copy t from stdin",
            "select $tag$ ' $tag$; drop table t",
            "select E'\\''; drop table t; --'",
            "select '\\'; drop table t; --'",
            "/* /* */ */ drop table t",
            "select U&'x'",
            "select 'unclosed",
            "frobnicate",
        ] {
            assert!(reading().check(sql, Postgres).is_err(), "{sql}");
        }
    }

    #[test]
    fn mysql_is_read_its_own_way() {
        for sql in [
            "select '\\'; drop table t; --'",
            "set names utf8mb4",
            "show tables",
            "select `update` from t",
            "select 1 # ; drop table t",
        ] {
            assert_eq!(reading().check(sql, MySql), Ok(()), "{sql}");
        }
        for sql in [
            "select 1 /*! ; drop table t */",
            "select /*+ x */ 1",
            "select { fn now() }",
            "select * from t into outfile '/tmp/x'",
            "select 1 --1; drop table t",
            "select load_file('/etc/passwd')",
            "set sql_mode = ''",
            "set names latin1",
            "set global read_only = 0",
            "prepare p from 'delete from t'",
        ] {
            assert!(reading().check(sql, MySql).is_err(), "{sql}");
        }
    }

    /// Allows every kind of statement.
    fn writing() -> DatabaseControlRules {
        DatabaseControlRules {
            statements: vec![
                Select,
                Insert,
                Update,
                Delete,
                Ddl,
                Grant,
                Transaction,
                Session,
                Show,
                Explain,
                Call,
                Maintenance,
            ],
            ..Default::default()
        }
    }

    #[test]
    fn nothing_is_hidden_from_the_reader() {
        let tag = "t".repeat(200);
        for sql in [
            format!("select ${tag}$ ' ${tag}$; drop table t; --'"),
            "select E''\n '\\' ' ; drop table t; --'".to_owned(),
            "select E'' -- and\n '\\' ' ; drop table t; --'".to_owned(),
        ] {
            assert!(reading().check(&sql, Postgres).is_err(), "{sql}");
        }
        for sql in [
            "update pg_settings set setting = 'off' where name = 'x'",
            "update pg_catalog.\"pg_settings\" set setting = 'off'",
        ] {
            assert!(writing().check(sql, Postgres).is_err(), "{sql}");
        }
        for sql in [
            "select $$'$$ from secret.t where '1'='1'",
            "select 1e5into outfile '/tmp/x'",
            "select 1 --\u{a0}1 into outfile '/tmp/x'",
        ] {
            assert!(writing().check(sql, MySql).is_err(), "{sql}");
        }
        let inserting = DatabaseControlRules {
            statements: vec![Insert],
            ..Default::default()
        };
        for (sql, dialect) in [
            (
                "insert into t values (1) on conflict (a) do update set a = 2",
                Postgres,
            ),
            (
                "insert into t values (1) on duplicate key update a = 2",
                MySql,
            ),
        ] {
            assert_eq!(
                inserting.check(sql, dialect),
                Err(SqlRefusal::Kind(SqlStatementKind::Update)),
                "{sql}"
            );
        }
    }

    #[test]
    fn only_named_statement_kinds_run() {
        let rules = DatabaseControlRules {
            statements: vec![Select, Insert],
            ..Default::default()
        };
        assert_eq!(
            rules.check("insert into t (a) values (1)", Postgres),
            Ok(())
        );
        assert_eq!(
            rules.check("update t set a = 1", Postgres),
            Err(SqlRefusal::Kind(SqlStatementKind::Update))
        );
        assert!(
            DatabaseControlRules::default()
                .check("select 1", Postgres)
                .is_err()
        );
    }

    #[test]
    fn denied_tables_are_not_named() {
        let mut rules = reading();
        rules.tables.deny = vec!["hr.salaries".into()];
        for sql in [
            "select * from hr.salaries",
            "select * from salaries",
            "select * from \"HR\".\"Salaries\"",
            "set search_path = hr",
        ] {
            assert!(rules.check(sql, Postgres).is_err(), "{sql}");
        }
        assert_eq!(
            rules.check("select * from public.salaries_old", Postgres),
            Ok(())
        );
    }

    #[test]
    fn mysql_stays_in_the_named_databases() {
        let mut rules = reading();
        rules.databases = vec!["app".into()];
        for sql in [
            "select * from app.t",
            "select a.x from app.t a",
            "use app",
            "show columns from t from app",
        ] {
            assert_eq!(rules.check(sql, MySql), Ok(()), "{sql}");
        }
        for sql in [
            "select * from other.t",
            "select * from (select 1) x, other.t",
            "use other",
            "show tables from other",
        ] {
            assert!(rules.check(sql, MySql).is_err(), "{sql}");
        }
    }

    #[test]
    fn a_wholly_denied_mysql_database_is_not_selected() {
        let mut rules = reading();
        rules.tables.deny = vec!["hr.*".into()];
        for sql in ["use hr", "use `HR`", "select * from hr.salaries"] {
            assert!(rules.check(sql, MySql).is_err(), "{sql}");
        }
        assert_eq!(rules.check("use app", MySql), Ok(()));
        assert!(!rules.allows_selecting("hr", MySql));
        // A PostgreSQL database is not the schema of the same name.
        assert!(rules.allows_selecting("hr", Postgres));

        // Under a limit the catalogue is not selected, listed or not. Its tables that
        // describe objects are read by their full names, and denying it counts.
        rules.databases = vec!["app".into(), "information_schema".into()];
        assert!(!rules.allows_selecting("information_schema", MySql));
        assert!(rules.check("use information_schema", MySql).is_err());
        let tables = "select * from information_schema.tables";
        assert_eq!(rules.check(tables, MySql), Ok(()));
        assert!(
            rules
                .check("select * from information_schema.processlist", MySql)
                .is_err()
        );
        rules.tables.deny = vec!["information_schema.*".into()];
        assert!(rules.check(tables, MySql).is_err());
    }

    #[test]
    fn mysql_statements_do_not_run_others() {
        let mut rules = writing();
        rules.statements.retain(|kind| *kind != Delete);
        for sql in [
            "select 1 -- \r'\n from t into outfile '/tmp/x' -- \r'",
            "begin not atomic delete from t; end",
            "begin not atomic execute immediate 'delete from t'; end",
            "set statement max_statement_time = 1 for delete from t",
            "analyze delete from t",
            "analyze format = json delete from t",
            "describe analyze delete from t",
        ] {
            assert!(rules.check(sql, MySql).is_err(), "{sql}");
        }
        rules.statements.retain(|kind| *kind != Call);
        assert!(
            rules
                .check(
                    "create event e on schedule at now() do delete from t",
                    MySql
                )
                .is_err()
        );
        assert!(
            rules
                .check(
                    "create trigger t before insert on a for each row set @x = 1",
                    MySql
                )
                .is_err()
        );
        for sql in [
            "begin",
            "begin work",
            "start transaction with consistent snapshot, read only",
            "rollback to savepoint a",
            "release savepoint a",
            "commit and no chain",
            "analyze table t",
            "describe t",
        ] {
            assert_eq!(writing().check(sql, MySql), Ok(()), "{sql}");
        }
    }

    #[test]
    fn mysql_databases_cannot_be_reached_by_any_form() {
        let mut rules = writing();
        rules.databases = vec!["app".into()];
        for sql in [
            "select * from (other.t)",
            "select * from (app.a), other.t",
            "select * from app.a straight_join other.t",
            "select * from app.a other use index for order by (i), other.t",
            "select * from app.a partition (p0), other.t",
            "select * from app.a other, (select 1) x, other.t",
            "delete from app.a using other.t, app.a",
            "insert other.t values (1)",
            "replace other.t values (1)",
            "truncate other.t",
            "with c as (select 1) update other.t set a = 1",
            "show create table other.t",
            "show create view other.v",
            "describe other.t",
            "select other.f(1)",
            "select other.t.c from app.a",
            "select * from other.1e5",
            "select * from other.123",
            "rename table app.a to other.b",
            "create index i on other.t (a)",
            "create table app.x like other.t",
            "grant select on other.* to u",
            "lock tables other.t read",
            "call other.p",
        ] {
            assert!(rules.check(sql, MySql).is_err(), "{sql}");
        }
        for sql in [
            "select a.x, a.y from app.t a where a.z = 1 order by a.x",
            "select t.id, u.name from app.t join app.u on t.id = u.id",
            "select d.x from (select 1 as x) as d",
            "select @@session.sql_mode, @@version_comment",
            "update app.t a set a.x = 1",
            "delete a from app.t a join app.u b using (id) where b.x = 1",
            "insert into app.t (a) values (1) on duplicate key update t.a = 2",
            "create database if not exists app",
            "select .5",
            "select extract(year from o.at), trim(both ' ' from o.name) from app.orders o",
        ] {
            assert_eq!(rules.check(sql, MySql), Ok(()), "{sql}");
        }
    }

    #[test]
    fn mysql_words_and_numbers_are_not_mistaken_for_clauses() {
        let mut rules = writing();
        rules.databases = vec!["app".into()];
        for sql in [
            "select a, .5from other.t",
            "select 1e5.5from other.t",
            "select * from app.order, other.secret",
            "select * from app.a join app.b on a.x = @limit, other.secret",
            "select * from app.a join app.b on values(a.x) is null, other.secret",
            "alter table app.t alter column c set default 1, rename to other.t",
            "create table app.t (a int) engine = merge union = (other.t)",
            "insert into app.trim (select * from other.secret)",
            "insert into trim (select * from other.secret)",
            "create table app.overlay (select * from other.t)",
            "select next value for other.s",
            "select nextval(other.s)",
            "select * from app.a join app.b on coalesce(a.x, b.y) = 1, other.secret",
            "select * from app.a join app.b on a.x in (select y from other.t)",
            "insert into app.t select a from app.u on duplicate key update a = (select b from other.t)",
        ] {
            assert!(rules.check(sql, MySql).is_err(), "{sql}");
        }
        for sql in [
            "select * from app.a join app.b on a.id = coalesce(b.id, a.x)",
            "insert into app.t select u.a, u.b from app.u on duplicate key update t.a = u.a, t.b = u.b",
        ] {
            assert_eq!(rules.check(sql, MySql), Ok(()), "{sql}");
        }
        for sql in [
            "select .5 into outfile '/tmp/x'",
            "select .5into outfile '/tmp/x'",
        ] {
            assert!(writing().check(sql, MySql).is_err(), "{sql}");
        }
        assert!(reading().check("select next value for s", MySql).is_err());

        rules.statements.retain(|kind| *kind != Call);
        for sql in [
            "create definer=user@localhost trigger t before insert on a for each row set @x = 1",
            "create or replace definer = `u`@`%` procedure p() select 1",
            // The host ends where MySQL says it does, not at the next word.
            "create definer=u@ trigger view before insert on app.a for each row set @x = 1",
            "create definer=u@localhost. procedure user() select 1",
            "create definer = current_user() view app.v as select 1",
        ] {
            assert!(rules.check(sql, MySql).is_err(), "{sql}");
        }
        for sql in [
            "create or replace algorithm = merge sql security invoker view app.v as select 1",
            "create temporary table app.x (a int)",
            "create table app.user (a int)",
        ] {
            assert_eq!(rules.check(sql, MySql), Ok(()), "{sql}");
        }
    }

    #[test]
    fn mysql_database_names_keep_their_case() {
        let mut rules = reading();
        rules.databases = vec!["Sales".into()];
        for sql in [
            "select * from Sales.t",
            "use Sales",
            "show tables from Sales",
            "show columns from t from Sales",
        ] {
            assert_eq!(rules.check(sql, MySql), Ok(()), "{sql}");
        }
        for sql in [
            "select * from sales.t",
            "use SALES",
            "show tables from sales",
        ] {
            assert!(rules.check(sql, MySql).is_err(), "{sql}");
        }
    }

    #[test]
    fn mysql_limits_cover_what_the_server_shows_of_others() {
        let mut named = reading();
        named.databases = vec!["app".into()];
        let mut denied = reading();
        denied.tables.deny = vec!["hr.*".into()];
        for sql in [
            "show binlog events",
            "show relaylog events",
            "show engine innodb status",
            "show processlist",
            "show full processlist",
            "show explain for 5",
            "show analyze for 5",
            "show replica status",
            "show create user current_user",
            "show grants",
            "select * from mysql.general_log",
            "select * from mysql.user",
            "use mysql",
            "use information_schema",
            "select * from information_schema.query_cache_info",
            "select * from information_schema.column_statistics",
            "select * from \u{130}nformation_schema.processlist",
            "use \u{130}nformation_schema",
            "select * from information_schema.processlist",
            "select * from information_schema.innodb_trx",
            "select * from performance_schema.threads",
            "describe sys.session",
            "use performance_schema",
        ] {
            assert_eq!(reading().check(sql, MySql), Ok(()), "{sql}");
            assert!(named.check(sql, MySql).is_err(), "{sql}");
            assert!(denied.check(sql, MySql).is_err(), "{sql}");
        }
        for sql in [
            "show table status where engine = 'InnoDB'",
            "show engines",
            "show full columns from t from app",
            "show global variables",
            "show count(*) warnings",
            "select column_name from information_schema.columns where table_name = 't'",
            "select information_schema.tables.table_name from information_schema.tables",
            "select * from app.processlist",
            "select sys.name from app.systems sys",
        ] {
            assert_eq!(named.check(sql, MySql), Ok(()), "{sql}");
            assert_eq!(denied.check(sql, MySql), Ok(()), "{sql}");
        }
        // Listed by name, the server's own schema is the administrator's choice.
        let mut listed = named.clone();
        listed.databases.push("performance_schema".into());
        assert_eq!(
            listed.check("select * from performance_schema.threads", MySql),
            Ok(())
        );
        for sql in [
            "show tables from hr",
            "show columns from salaries from hr",
            "show index from salaries in hr",
        ] {
            assert!(denied.check(sql, MySql).is_err(), "{sql}");
        }
        assert_eq!(
            reading().check(
                "select substring_index('a.b', '.', 1), monthname(now()), to_base64('x')",
                MySql,
            ),
            Ok(())
        );
    }

    #[test]
    fn postgres_limits_cover_what_the_server_shows() {
        let mut named = reading();
        named.databases = vec!["app".into()];
        let mut denied = reading();
        denied.tables.deny = vec!["hr.*".into()];
        for sql in [
            "select query from pg_stat_activity",
            "select most_common_vals from pg_catalog.pg_stats",
            "select * from \"pg_shadow\"",
            "table pg_stat_statements",
            "select * from pg_stat_wal_receiver",
            "select * from information_schema._pg_user_mappings",
            "select * from pg_toast.pg_toast_16385",
            "select c.relname from pg_class c, pg_file_settings",
            // Words that end a list of tables in MySQL name one in PostgreSQL.
            "select * from pg_class lock, pg_file_settings",
            "select * from pg_class set, pg_toast.pg_toast_1",
        ] {
            assert_eq!(reading().check(sql, Postgres), Ok(()), "{sql}");
            assert!(named.check(sql, Postgres).is_err(), "{sql}");
            assert!(denied.check(sql, Postgres).is_err(), "{sql}");
        }
        // Any function allowed is not one that reads the server's own data.
        let mut any = denied.clone();
        any.functions.mode = SqlFunctionMode::Any;
        for sql in [
            "select * from pg_lock_status()",
            "select pg_stat_get_wal_senders()",
        ] {
            assert!(any.check(sql, Postgres).is_err(), "{sql}");
        }
        let mut copying = denied.clone();
        copying.copy = SqlCopyMode::Out;
        assert_eq!(
            copying.check("copy pg_file_settings (name) to stdout", Postgres),
            Err(SqlRefusal::ServerWide)
        );
        assert_eq!(
            named.check("set search_path to public, pg_catalog", Postgres),
            Ok(())
        );
        for sql in [
            "select relname from pg_catalog.pg_class",
            "select * from information_schema.tables",
            "select c.relname from pg_class c join pg_namespace n on n.oid = c.relnamespace",
            "select o.pg_id from public.pg_orders o",
        ] {
            assert_eq!(denied.check(sql, Postgres), Ok(()), "{sql}");
        }
    }

    #[test]
    fn statements_inside_others_need_their_own_kinds() {
        let mut rules = writing();
        rules
            .statements
            .retain(|kind| !matches!(kind, Delete | Grant));
        for sql in [
            "create table x as with d as (delete from t returning *) select * from d",
            "create table x as (with d as (with y as (select 1) delete from t returning *) \
             select * from d)",
            "create schema s grant select on all tables in schema public to public",
            "create schema s create table a (b int)",
            "create user u superuser",
            "alter role u superuser",
            "drop user u",
            "alter default privileges grant select on tables to public",
            "alter system set statement_timeout = 0",
        ] {
            assert!(rules.check(sql, Postgres).is_err(), "{sql}");
        }
        for sql in [
            "create table x as with d as (select 1) select * from d",
            "create schema if not exists s",
            "drop table role",
        ] {
            assert_eq!(rules.check(sql, Postgres), Ok(()), "{sql}");
        }
        assert!(rules.check("rename user a to b", MySql).is_err());

        for sql in [
            "drop owned by u",
            "alter table t owner to u",
            "alter schema s owner to u",
            "alter table t disable row level security",
            "create policy p on t using (true)",
            "drop policy p on t",
        ] {
            assert!(rules.check(sql, Postgres).is_err(), "{sql}");
        }
        for sql in [
            "alter table t add column owned int",
            "alter table t set (fillfactor = 70)",
            "alter database d rename to e",
        ] {
            assert_eq!(rules.check(sql, Postgres), Ok(()), "{sql}");
        }
        assert_eq!(
            rules.check("alter database app character set utf8mb4", MySql),
            Ok(())
        );
        // Not even with every kind of statement allowed.
        for sql in [
            "alter database d set search_path = s",
            "alter database d set role = r",
            "alter role u in database d reset all",
        ] {
            assert!(writing().check(sql, Postgres).is_err(), "{sql}");
        }
    }

    #[test]
    fn copy_goes_only_the_allowed_way() {
        let mut rules = reading();
        rules.copy = SqlCopyMode::Out;
        assert_eq!(rules.check("copy (select 1) to stdout", Postgres), Ok(()));
        assert!(rules.check("copy t from stdin", Postgres).is_err());
    }

    #[test]
    fn rules_that_contradict_themselves_are_not_saved() {
        let mut rules = reading();
        assert_eq!(rules.validate(), Ok(()));
        rules.statements.push(Insert);
        assert!(rules.validate().is_err());
    }
}
