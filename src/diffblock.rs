//! Colors for a Markdown `diff` block that also names its code's language, as
//! in ```` ```diff rust ````: the code is lexed as that language, over the
//! tints `leaf diff` puts behind changed lines and words.

use ratatui::style::{Color, Style};

use crate::difftint::Palette;
use crate::linediff::{self, Changes};
use crate::render::{DIM, code_style};
use crate::syntax;

/// How a patch line other than code starts. File headers (`---` and `+++`)
/// aren't here, as a removed or an added line can look the same.
const HEADERS: [&str; 15] = [
    "@@",
    "\\ ",
    "diff --git ",
    "index ",
    "new file mode ",
    "deleted file mode ",
    "old mode ",
    "new mode ",
    "similarity index ",
    "dissimilarity index ",
    "rename from ",
    "rename to ",
    "copy from ",
    "copy to ",
    "Binary files ",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Header,
    Context,
    Removed,
    Added,
}

/// A block's styles, one per character, and what fills each line to the edge.
pub struct DiffBlock {
    pub styles: Vec<Style>,
    pub fills: Vec<Option<Color>>,
}

impl DiffBlock {
    /// `None` when `lang` isn't one leaf can lex, or the block is too long to.
    pub fn new(text: &str, lang: &str, tints: Palette) -> Option<Self> {
        if text.len() > syntax::MAX_BYTES || !syntax::knows(lang) {
            return None;
        }
        let lines: Vec<&str> = text.split('\n').collect();
        let kinds = classify(&lines);
        // Each line's code without its marker, and nothing for a header, so
        // the lexer never sees the patch around the code.
        let code: Vec<&str> = lines
            .iter()
            .zip(&kinds)
            .map(|(line, kind)| match kind {
                Line::Header => "",
                Line::Context => line.strip_prefix(' ').unwrap_or(line),
                Line::Removed | Line::Added => &line[1..],
            })
            .collect();
        let tokens = lex(&code, &kinds, lang)?;
        let words = changed_words(&code, &kinds);
        let mut block = DiffBlock {
            styles: Vec::with_capacity(text.len()),
            fills: Vec::with_capacity(lines.len()),
        };
        let mut token = tokens.into_iter();
        for (n, line) in lines.iter().enumerate() {
            let (marker, fill, word) = match kinds[n] {
                Line::Header => (Style::default().fg(DIM), None, None),
                Line::Context => (Style::default(), None, None),
                Line::Removed => (
                    code_style(syntax::Kind::Removed),
                    Some(tints.removed),
                    Some(tints.removed_word),
                ),
                Line::Added => (
                    code_style(syntax::Kind::Added),
                    Some(tints.added),
                    Some(tints.added_word),
                ),
            };
            let tinted = |style: Style, tint: Option<Color>| match tint {
                Some(tint) => style.bg(tint),
                None => style,
            };
            let before = line.chars().count() - code[n].chars().count();
            block
                .styles
                .extend(std::iter::repeat_n(tinted(marker, fill), before));
            for at in 0..code[n].chars().count() {
                let kind = token.next().unwrap_or(syntax::Kind::Plain);
                let changed = words[n].iter().any(|range| range.contains(&at));
                let tint = if changed { word } else { fill };
                block.styles.push(tinted(code_style(kind), tint));
            }
            // The line ending, which both texts have.
            token.next();
            block.styles.push(Style::default());
            block.fills.push(fill);
        }
        Some(block)
    }
}

/// A token kind for each character of `code`, line endings included. Each hunk
/// is lexed alone, so a comment left open in one doesn't color the next.
fn lex(code: &[&str], kinds: &[Line], lang: &str) -> Option<Vec<syntax::Kind>> {
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < code.len() {
        if kinds[at] == Line::Header {
            tokens.push(syntax::Kind::Plain);
            at += 1;
            continue;
        }
        let end = at
            + kinds[at..]
                .iter()
                .take_while(|&&k| k != Line::Header)
                .count();
        let side = |skip| {
            let text = (at..end)
                .filter(|&n| kinds[n] != skip)
                .map(|n| code[n])
                .collect::<Vec<_>>()
                .join("\n");
            let mut found = syntax::kinds(&text, Some(lang));
            if found.is_empty() && !text.is_empty() {
                return None;
            }
            found.push(syntax::Kind::Plain);
            Some(found.into_iter())
        };
        let mut old = side(Line::Added)?;
        let mut new = side(Line::Removed)?;
        for n in at..end {
            let len = code[n].chars().count() + 1;
            if kinds[n] == Line::Context {
                old.nth(len - 1);
            }
            let source = if kinds[n] == Line::Removed {
                &mut old
            } else {
                &mut new
            };
            tokens.extend(source.take(len));
        }
        at = end;
    }
    Some(tokens)
}

fn classify(lines: &[&str]) -> Vec<Line> {
    let starts = |n: usize, with: &str| lines.get(n).is_some_and(|line| line.starts_with(with));
    // `---` and `+++` name a file only right above its first hunk.
    let names_file = |n: usize| {
        starts(n, "--- ") && starts(n + 1, "+++ ") && (starts(n + 2, "@@") || n + 2 == lines.len())
    };
    let mut kinds = Vec::with_capacity(lines.len());
    let (mut old, mut new) = (0u32, 0u32);
    while kinds.len() < lines.len() {
        let n = kinds.len();
        if HEADERS.iter().any(|header| starts(n, header)) {
            if !starts(n, "\\ ") {
                [(_, old), (_, new)] = crate::diff::hunk_ranges(lines[n]).unwrap_or_default();
            }
            kinds.push(Line::Header);
        } else if old == 0 && new == 0 && names_file(n) {
            kinds.extend([Line::Header; 2]);
        } else if starts(n, "-") {
            old = old.saturating_sub(1);
            kinds.push(Line::Removed);
        } else if starts(n, "+") {
            new = new.saturating_sub(1);
            kinds.push(Line::Added);
        } else {
            old = old.saturating_sub(1);
            new = new.saturating_sub(1);
            kinds.push(Line::Context);
        }
    }
    kinds
}

/// The changed characters of each line that pairs with one on the other side,
/// paired and compared as `leaf diff` does.
fn changed_words(code: &[&str], kinds: &[Line]) -> Vec<Vec<std::ops::Range<usize>>> {
    let mut words = vec![Vec::new(); code.len()];
    let run =
        |from: usize, kind: Line| from + kinds[from..].iter().take_while(|&&k| k == kind).count();
    let mut at = 0;
    while at < code.len() {
        let middle = run(at, Line::Removed);
        let end = run(middle, Line::Added);
        if end == at {
            at += 1;
            continue;
        }
        let (old, new) = (&code[at..middle], &code[middle..end]);
        let shift = linediff::alignment(old, new);
        for (left, right) in linediff::pairs(old.len(), new.len(), shift) {
            if let (Some(left), Some(right)) = (left, right) {
                let changes = Changes::between(old[left], new[right]);
                words[at + left] = changes.old;
                words[middle + right] = changes.new;
            }
        }
        at = end;
    }
    words
}
