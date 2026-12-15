//! Completions for the database viewer's SQL drawer. It reads the statement
//! around the cursor, decides whether a table, a column or any word fits there,
//! and offers SQL keywords, the database's tables, and the columns leaf has
//! seen for the tables the statement names.

use std::collections::HashMap;

use crate::database::{self, Table};

/// The most suggestions kept for one word. The popup scrolls through them.
const LIMIT: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Keyword,
    Table,
    Column,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Keyword => "keyword",
            Self::Table => "table",
            Self::Column => "column",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// What the popup shows.
    pub label: String,
    /// What replaces the word being typed.
    pub text: String,
    pub kind: Kind,
}

/// Suggestions for the word that ends at the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    /// The byte where the replaced word starts. It ends at the cursor.
    pub start: usize,
    pub items: Vec<Item>,
    pub selected: usize,
}

impl Completion {
    /// Suggestions for the cursor in `text`, or `None` when nothing fits there.
    /// `columns` maps a table's key to the columns leaf has read for it.
    pub fn suggest(
        text: &str,
        cursor: usize,
        tables: &[Table],
        columns: &HashMap<String, Vec<String>>,
    ) -> Option<Self> {
        let lexed = Lexed::new(text);
        if lexed.quiet.iter().any(|range| range.contains(&cursor)) {
            return None;
        }
        let start = text[..cursor]
            .char_indices()
            .rev()
            .take_while(|&(_, c)| word_char(c) || c == '.')
            .last()
            .map_or(cursor, |(i, _)| i);
        let word = &text[start..cursor];
        if word.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let statement = lexed.statement(cursor);
        let before: Vec<&Token> = statement.iter().filter(|t| t.end <= start).collect();
        let context = Context::of(&before);

        let (start, prefix, qualified) = match word.rfind('.') {
            Some(dot) => (start + dot + 1, &word[dot + 1..], Some(&word[..dot])),
            None => (start, word, None),
        };
        let matches = |name: &str| {
            name.len() > prefix.len()
                && name
                    .get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        };

        let mut items = Vec::new();
        if context == Context::Table {
            for table in tables {
                let name_matches = match (qualified, &table.schema) {
                    (Some(q), Some(schema)) => q.eq_ignore_ascii_case(schema),
                    (Some(_), None) => false,
                    (None, _) => true,
                };
                if name_matches && matches(&table.name) {
                    items.push(Item {
                        label: table.label(),
                        text: bare(&table.name),
                        kind: Kind::Table,
                    });
                }
            }
        } else {
            let named = mentioned(statement);
            let mut seen = Vec::new();
            for table in tables {
                let is_named = named.iter().any(|name| table_named(table, name));
                let is_qualifier = qualified.is_some_and(|q| table_named(table, q));
                if !(is_named && qualified.is_none() || is_qualifier) {
                    continue;
                }
                for column in columns.get(&table.key()).into_iter().flatten() {
                    if matches(column) && !seen.contains(column) {
                        seen.push(column.clone());
                        items.push(Item {
                            label: column.clone(),
                            text: bare(column),
                            kind: Kind::Column,
                        });
                    }
                }
            }
            if qualified.is_none() && !prefix.is_empty() {
                let upper = !prefix.chars().any(|c| c.is_ascii_lowercase());
                let mut keywords: Vec<&str> =
                    KEYWORDS.iter().copied().filter(|k| matches(k)).collect();
                keywords.sort_by_key(|k| (k.len(), *k));
                items.extend(keywords.into_iter().map(|keyword| Item {
                    label: keyword.into(),
                    text: if upper {
                        keyword.into()
                    } else {
                        keyword.to_ascii_lowercase()
                    },
                    kind: Kind::Keyword,
                }));
            }
        }
        let open = !prefix.is_empty() || qualified.is_some() || context != Context::Any;
        items.truncate(LIMIT);
        (open && !items.is_empty()).then_some(Self {
            start,
            items,
            selected: 0,
        })
    }

    pub fn current(&self) -> Option<&Item> {
        self.items.get(self.selected)
    }

    pub fn step(&mut self, down: bool) {
        let last = self.items.len().saturating_sub(1);
        self.selected = if down {
            if self.selected >= last {
                0
            } else {
                self.selected + 1
            }
        } else if self.selected == 0 {
            last
        } else {
            self.selected - 1
        };
    }
}

/// What the grammar expects where the cursor is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Context {
    Table,
    Column,
    Any,
}

impl Context {
    fn of(before: &[&Token]) -> Self {
        let clause = before
            .iter()
            .rev()
            .find_map(|token| token.word().filter(|w| clause_keyword(w)));
        match before.last() {
            Some(token) if token.comma => match clause.as_deref() {
                Some("FROM") => Self::Table,
                Some("SELECT" | "BY" | "SET") => Self::Column,
                _ => Self::Any,
            },
            Some(token) => match token.word().as_deref() {
                Some("FROM" | "JOIN" | "INTO" | "UPDATE" | "TABLE") => Self::Table,
                Some(
                    "SELECT" | "WHERE" | "AND" | "OR" | "ON" | "BY" | "SET" | "HAVING" | "DISTINCT"
                    | "NOT",
                ) => Self::Column,
                _ => Self::Any,
            },
            None => Self::Any,
        }
    }
}

fn clause_keyword(word: &str) -> bool {
    matches!(
        word,
        "SELECT"
            | "FROM"
            | "JOIN"
            | "WHERE"
            | "BY"
            | "HAVING"
            | "SET"
            | "INTO"
            | "UPDATE"
            | "VALUES"
            | "LIMIT"
            | "ON"
            | "USING"
    )
}

#[derive(Debug)]
struct Token {
    /// An identifier or keyword, with quotes removed. Empty for a comma or other punctuation.
    text: String,
    quoted: bool,
    comma: bool,
    semicolon: bool,
    end: usize,
}

impl Token {
    /// The token as an upper-case keyword, when it is an unquoted word.
    fn word(&self) -> Option<String> {
        (!self.quoted && !self.text.is_empty()).then(|| self.text.to_ascii_uppercase())
    }
}

/// The statement text split into tokens, and the string literals and comments
/// where completion stays quiet.
struct Lexed {
    tokens: Vec<Token>,
    quiet: Vec<std::ops::Range<usize>>,
}

impl Lexed {
    fn new(text: &str) -> Self {
        let mut tokens = Vec::new();
        let mut quiet = Vec::new();
        let mut chars = text.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            let until = |close: &str, chars: &mut std::iter::Peekable<std::str::CharIndices>| {
                let end = text[i + c.len_utf8()..]
                    .find(close)
                    .map_or(text.len(), |at| i + c.len_utf8() + at + close.len());
                while chars.peek().is_some_and(|&(j, _)| j < end) {
                    chars.next();
                }
                end
            };
            match c {
                '\'' => {
                    // A cursor right after the closing quote is outside the literal.
                    let end = until("'", &mut chars);
                    let closed = end > i + 1 && text[..end].ends_with('\'');
                    quiet.push(i + 1..if closed { end } else { end + 1 });
                }
                '-' if text[i..].starts_with("--") => {
                    let end = until("\n", &mut chars);
                    quiet.push(i + 1..end + 1);
                }
                '/' if text[i..].starts_with("/*") => {
                    let end = until("*/", &mut chars);
                    quiet.push(i + 1..end + 1);
                }
                '"' | '`' | '[' => {
                    let close = if c == '[' { "]" } else { &text[i..i + 1] };
                    let end = until(close, &mut chars);
                    let inner_end = if text[..end].ends_with(close) && end > i + 1 {
                        end - 1
                    } else {
                        end
                    };
                    tokens.push(Token {
                        text: text[i + 1..inner_end].into(),
                        quoted: true,
                        comma: false,
                        semicolon: false,
                        end,
                    });
                }
                c if word_char(c) => {
                    let mut end = i + c.len_utf8();
                    while let Some(&(j, next)) = chars.peek() {
                        if !word_char(next) {
                            break;
                        }
                        end = j + next.len_utf8();
                        chars.next();
                    }
                    tokens.push(Token {
                        text: text[i..end].into(),
                        quoted: false,
                        comma: false,
                        semicolon: false,
                        end,
                    });
                }
                c if c.is_whitespace() => {}
                c => tokens.push(Token {
                    text: if c == '.' { ".".into() } else { String::new() },
                    quoted: false,
                    comma: c == ',',
                    semicolon: c == ';',
                    end: i + c.len_utf8(),
                }),
            }
        }
        Self { tokens, quiet }
    }

    /// The tokens of the statement that holds the cursor.
    fn statement(&self, cursor: usize) -> &[Token] {
        let from = self
            .tokens
            .iter()
            .rposition(|t| t.semicolon && t.end <= cursor)
            .map_or(0, |i| i + 1);
        let to = self.tokens[from..]
            .iter()
            .position(|t| t.semicolon)
            .map_or(self.tokens.len(), |i| from + i);
        &self.tokens[from..to]
    }
}

/// The table names a statement reads or writes: the word after `FROM`, `JOIN`,
/// `UPDATE` or `INTO`, and each name in a comma list after `FROM`.
fn mentioned(statement: &[Token]) -> Vec<String> {
    let mut names = Vec::new();
    let mut clause = None;
    let mut expect = false;
    let mut i = 0;
    while i < statement.len() {
        let token = &statement[i];
        let word = token.word();
        if let Some(w) = word.as_deref().filter(|w| clause_keyword(w)) {
            clause = Some(w.to_owned());
            expect = matches!(w, "FROM" | "JOIN" | "UPDATE" | "INTO");
        } else if token.comma {
            expect = clause.as_deref() == Some("FROM");
        } else if expect && !token.text.is_empty() && token.text != "." {
            // Keep `schema.table` together.
            let mut name = token.text.clone();
            while statement.get(i + 1).is_some_and(|t| t.text == ".")
                && let Some(next) = statement.get(i + 2).filter(|t| !t.text.is_empty())
            {
                name = format!("{name}.{}", next.text);
                i += 2;
            }
            names.push(name);
            expect = false;
        }
        i += 1;
    }
    names
}

fn table_named(table: &Table, name: &str) -> bool {
    table.name.eq_ignore_ascii_case(name) || table.label().eq_ignore_ascii_case(name)
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// A name as it can be typed: bare when it is a plain identifier, quoted otherwise.
fn bare(name: &str) -> String {
    let plain = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(name));
    if plain {
        name.to_owned()
    } else {
        database::identifier(name)
    }
}

/// SQLite's keywords (sqlite.org/lang_keywords.html), with a few common
/// PostgreSQL ones.
const KEYWORDS: &[&str] = &[
    "ABORT",
    "ACTION",
    "ADD",
    "AFTER",
    "ALL",
    "ALTER",
    "ALWAYS",
    "ANALYZE",
    "AND",
    "AS",
    "ASC",
    "ATTACH",
    "AUTOINCREMENT",
    "BEFORE",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONFLICT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DEFERRABLE",
    "DEFERRED",
    "DELETE",
    "DESC",
    "DETACH",
    "DISTINCT",
    "DO",
    "DROP",
    "EACH",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXCLUDE",
    "EXCLUSIVE",
    "EXISTS",
    "EXPLAIN",
    "FAIL",
    "FALSE",
    "FILTER",
    "FIRST",
    "FOLLOWING",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GENERATED",
    "GLOB",
    "GROUP",
    "GROUPS",
    "HAVING",
    "IF",
    "IGNORE",
    "ILIKE",
    "IMMEDIATE",
    "IN",
    "INDEX",
    "INDEXED",
    "INITIALLY",
    "INNER",
    "INSERT",
    "INSTEAD",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LAST",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MATCH",
    "MATERIALIZED",
    "NATURAL",
    "NO",
    "NOT",
    "NOTHING",
    "NOTNULL",
    "NULL",
    "NULLS",
    "OF",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OTHERS",
    "OUTER",
    "OVER",
    "PARTITION",
    "PLAN",
    "PRAGMA",
    "PRECEDING",
    "PRIMARY",
    "QUERY",
    "RAISE",
    "RANGE",
    "RECURSIVE",
    "REFERENCES",
    "REGEXP",
    "REINDEX",
    "RELEASE",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWS",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "TABLE",
    "TEMP",
    "TEMPORARY",
    "THEN",
    "TIES",
    "TO",
    "TRANSACTION",
    "TRIGGER",
    "TRUE",
    "UNBOUNDED",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VIEW",
    "VIRTUAL",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
    "WITHOUT",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn table(name: &str) -> Table {
        Table {
            schema: None,
            name: name.into(),
            view: false,
        }
    }

    fn tables() -> Vec<Table> {
        [
            "albums",
            "artists",
            "employees",
            "playlist_track",
            "playlists",
        ]
        .map(table)
        .to_vec()
    }

    fn columns() -> HashMap<String, Vec<String>> {
        HashMap::from([(
            "employees".into(),
            vec!["EmployeeId".into(), "LastName".into(), "Title".into()],
        )])
    }

    /// Suggestions with the cursor at the end of `text`, as `label` strings.
    fn labels(text: &str) -> Vec<String> {
        labels_at(text, text.len())
    }

    fn labels_at(text: &str, cursor: usize) -> Vec<String> {
        Completion::suggest(text, cursor, &tables(), &columns())
            .map(|c| c.items.into_iter().map(|item| item.label).collect())
            .unwrap_or_default()
    }

    #[test]
    fn keywords_match_the_typed_prefix_shortest_first() {
        assert_eq!(labels("S"), ["SET", "SELECT", "SAVEPOINT"]);
        assert_eq!(labels("Sel"), ["SELECT"]);
        assert_eq!(&labels("A")[..5], ["AS", "ADD", "ALL", "AND", "ASC"]);
    }

    #[test]
    fn a_keyword_follows_the_case_of_what_was_typed() {
        let lower = Completion::suggest("sel", 3, &tables(), &columns()).unwrap();
        assert_eq!(lower.items[0].text, "select");
        let upper = Completion::suggest("SEL", 3, &tables(), &columns()).unwrap();
        assert_eq!(upper.items[0].text, "SELECT");
    }

    #[test]
    fn tables_follow_from_and_join_even_before_a_letter_is_typed() {
        assert_eq!(labels("select * from ").len(), 5);
        assert_eq!(labels("select * from em"), ["employees"]);
        assert_eq!(
            labels("select * from employees e join pl"),
            ["playlist_track", "playlists"]
        );
        assert_eq!(
            labels("select * from employees, p"),
            ["playlist_track", "playlists"]
        );
    }

    #[test]
    fn columns_of_the_named_tables_come_before_keywords() {
        assert_eq!(
            labels("select * from employees where "),
            ["EmployeeId", "LastName", "Title"]
        );
        assert_eq!(
            labels("select * from employees where l"),
            ["LastName", "LAST", "LEFT", "LIKE", "LIMIT"]
        );
        // The table comes later in the statement than the cursor.
        assert_eq!(labels_at("select ti from employees", 9)[0], "Title");
    }

    #[test]
    fn a_qualified_name_completes_that_tables_columns_after_the_dot() {
        let text = "select employees.La";
        let completion = Completion::suggest(text, text.len(), &tables(), &columns()).unwrap();
        assert_eq!(completion.start, "select employees.".len());
        assert_eq!(completion.items[0].text, "LastName");
    }

    #[test]
    fn a_finished_word_strings_and_comments_get_no_suggestions() {
        assert!(labels("select").is_empty());
        assert!(labels("select * from employees where Title = 'Sa").is_empty());
        assert!(labels("-- sel").is_empty());
        assert!(labels("select 12").is_empty());
        assert!(labels("select ").is_empty());
    }

    #[test]
    fn only_the_statement_at_the_cursor_names_tables() {
        assert!(labels("select * from employees; select * from albums where ").is_empty());
    }

    #[test]
    fn names_that_need_quotes_are_inserted_quoted() {
        assert_eq!(bare("order"), "\"order\"");
        assert_eq!(bare("my table"), "\"my table\"");
        assert_eq!(bare("invoice_items"), "invoice_items");
    }

    #[test]
    fn stepping_wraps_around_the_list() {
        let mut completion = Completion::suggest("S", 1, &tables(), &columns()).unwrap();
        completion.step(false);
        assert_eq!(completion.selected, 2);
        completion.step(true);
        assert_eq!(completion.selected, 0);
    }
}
