//! Counts tokens as Claude does since Opus 4.7, and as OpenAI's models do,
//! without asking the server.
//!
//! OpenAI's tokenizer is public. The `bpe-openai` crate holds it.
//!
//! Claude's tokenizer is not public. The pieces of text that cost one token,
//! and the rules to split a text, come from `ctok` by Sander Land:
//! <https://github.com/sanderland/ctok>, version 1.4.0. This is only its core.
//! It leaves out older models, and rare cases such as accents that are saved
//! apart from their letter.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde::Deserialize;

/// Where a word starts and ends, and that its first letter is a capital.
/// These are not valid characters, so no text needs them.
const START: char = '\u{fdd0}';
const END: char = '\u{fdd1}';
const CAPITAL: char = '\u{fdd2}';

/// Other symbols that behave like the ones on a keyboard.
const SYMBOLS: &str = "—»«•°„–−£§€…√→（№†└│├·─═█";

#[derive(Deserialize)]
struct Data {
    /// Each costs one token.
    pieces: Vec<String>,
    /// The first bytes of a character, in hex, that cost one token together.
    starts: HashSet<String>,
}

struct Pieces {
    /// Leads from a piece without its last letter, and that letter, to the
    /// longer piece. 0 is the empty piece.
    next: HashMap<(usize, char), usize>,
    /// Whether it is a real piece, or only the start of a longer one.
    real: Vec<bool>,
    starts: HashSet<String>,
}

static PIECES: LazyLock<Pieces> = LazyLock::new(|| {
    let data: Data = serde_json::from_str(include_str!("ctok/pieces.json"))
        .expect("the file is built in");
    let mut next = HashMap::new();
    let mut real = vec![false];
    for piece in data.pieces {
        let piece = piece
            .replace("⟨bow⟩", &START.to_string())
            .replace("⟨eow⟩", &END.to_string())
            .replace("⟨shift⟩", &CAPITAL.to_string());
        let mut at = 0;
        for c in piece.chars() {
            at = *next.entry((at, c)).or_insert_with(|| {
                real.push(false);
                real.len() - 1
            });
        }
        real[at] = true;
    }
    Pieces {
        next,
        real,
        starts: data.starts,
    }
});

/// Counts as OpenAI's models do since GPT-4o. In real calls, GPT-6 counted the
/// same, plus 6 tokens around each message.
pub fn count_openai(text: &str) -> i64 {
    bpe_openai::o200k_base().count(text) as i64
}

/// The smallest number of pieces that make up the text, as Claude counts.
pub fn count(text: &str) -> i64 {
    let text = mark(text);
    // The cost of the text before each position.
    let mut cost = vec![i64::MAX; text.len() + 1];
    cost[0] = 0;
    for start in 0..text.len() {
        let one_more = cost[start] + 1;
        let mut piece = 0;
        let mut found = false;
        for (at, &c) in text.iter().enumerate().skip(start) {
            let Some(&longer) = PIECES.next.get(&(piece, c)) else {
                break;
            };
            piece = longer;
            if PIECES.real[piece] {
                cost[at + 1] = cost[at + 1].min(one_more);
                found |= at == start;
            }
        }
        if !found {
            let all = cost[start] + bytes(text[start]);
            cost[start + 1] = cost[start + 1].min(all);
        }
    }
    cost[text.len()]
}

/// What a character costs that is not a piece: one token for its first bytes,
/// and one for each byte after them.
fn bytes(c: char) -> i64 {
    let mut hex = String::new();
    let mut known = 1;
    let length = c.len_utf8();
    for (i, byte) in c.encode_utf8(&mut [0; 4]).bytes().enumerate() {
        hex += &format!("{byte:02x}");
        if PIECES.starts.contains(&hex) {
            known = i + 1;
        }
    }
    (length - known + 1) as i64
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Word,
    Digit,
    Symbol,
    Space,
    /// Symbols and numbers that are not on a keyboard.
    OtherSymbol,
    OtherNumber,
    /// Such as Chinese letters and emoji, which are not grouped into words.
    Single,
}

use Kind::*;

fn kind(c: char) -> Kind {
    let wide = c >= '\u{10000}';
    match c {
        '0'..='9' => Digit,
        _ if c.is_whitespace() => Space,
        _ if c.is_ascii_punctuation() || SYMBOLS.contains(c) => Symbol,
        // Chinese, Korean and the signs that belong to them
        '\u{3001}'..='\u{303f}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7af}'
        | '\u{f900}'..='\u{faff}' => Single,
        _ if wide => Single,
        _ if c.is_alphabetic() => Word,
        _ if c.is_numeric() => OtherNumber,
        _ => OtherSymbol,
    }
}

/// Marks the words. One space between two marked parts costs nothing.
fn mark(text: &str) -> Vec<char> {
    let text: Vec<char> = text
        .chars()
        .filter(|&c| !c.is_control() || matches!(c, '\t' | '\n'))
        .filter(|c| !matches!(c, '\u{e000}'..='\u{f8ff}' | START..=CAPITAL))
        .map(|c| match c {
            '\u{3000}' | '\t' | '\n' => c,
            _ if c.is_whitespace() => ' ',
            _ => c,
        })
        .collect();
    let runs = runs(&text);
    let mut marked = Vec::with_capacity(text.len() * 2);
    for (i, &(kind, run)) in runs.iter().enumerate() {
        let before = i.checked_sub(1).map(|i| runs[i]);
        let after = runs.get(i + 1);
        match kind {
            Word => {
                // In "it's", the apostrophe already starts the "s".
                let joined = before.is_some_and(|(_, run)| run == ['\''])
                    && ends_contraction(run)
                    && !i.checked_sub(2).is_some_and(|i| has_ends(runs[i].0));
                let capital = run[0].is_uppercase()
                    && !run[1..].iter().any(|c| c.is_uppercase());
                if capital {
                    marked.push(CAPITAL);
                }
                if !joined {
                    marked.push(START);
                }
                if capital {
                    marked.extend(run[0].to_lowercase());
                    marked.extend(&run[1..]);
                } else {
                    marked.extend(run);
                }
                marked.push(END);
            }
            _ if has_ends(kind) => {
                let quote = run == ['\''] && after.is_some_and(|a| a.0 == Word);
                let space =
                    before.is_some_and(|(_, run)| run.ends_with(&[' ']));
                if space && !quote {
                    marked.push(START);
                }
                marked.extend(run);
                if after.is_some_and(|(_, run)| {
                    run[0] == ' ' && !run.starts_with(&[' ', ' '])
                }) {
                    marked.push(END);
                }
            }
            _ => marked.extend(run),
        }
    }
    let mut at = 0;
    marked
        .iter()
        .copied()
        .filter(|&c| {
            at += 1;
            let after = &marked[at..];
            !(c == ' '
                && at > 1
                && marked[at - 2] == END
                && (after.starts_with(&[START])
                    || after.starts_with(&[CAPITAL, START])))
        })
        .collect()
}

/// Groups characters of the same kind.
fn runs(text: &[char]) -> Vec<(Kind, &[char])> {
    let mut runs = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let kind = kind(text[start]);
        let length = text[start..]
            .iter()
            .take_while(|&&c| {
                self::kind(c) == kind
                    || is_style(c)
                        && !matches!(kind, Word | Digit | Symbol | Space)
            })
            .count();
        runs.push((kind, &text[start..start + length]));
        start += length;
    }
    runs
}

/// Chooses how the character before it looks, such as a colorful heart.
fn is_style(c: char) -> bool {
    matches!(c, '\u{fe00}'..='\u{fe0f}')
}

/// Whether a space next to it is part of it, as with words.
fn has_ends(kind: Kind) -> bool {
    matches!(kind, Symbol | OtherSymbol | OtherNumber)
}

fn ends_contraction(word: &[char]) -> bool {
    let word: String = word.iter().collect();
    matches!(&*word, "s" | "t" | "d" | "m" | "ll" | "re" | "ve")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers are from OpenAI's `tiktoken` 0.14.0.
    #[test]
    fn openai_tokens_equal_its_own_library() {
        for (text, tokens) in [
            ("", 0),
            (include_str!("texts/english.txt"), 199),
            (include_str!("texts/code.txt"), 267),
            (include_str!("texts/vietnamese.txt"), 223),
            ("日本語、です。 🎉 <|endoftext|>", 14),
        ] {
            assert_eq!(count_openai(text), tokens, "{text}");
        }
    }

    /// The numbers are from `ctok` 1.4.0.
    #[test]
    fn rare_text_is_split_as_in_ctok() {
        for (text, tokens) in [
            ("", 0),
            ("hello, world", 4),
            ("it's I'll 'quoted' x's", 13),
            ("NASA Title GaN 12345", 11),
            ("⚠\u{fe0f} warning ❤\u{fe0f} ok 🎉", 18),
            ("日本語、です。", 6),
            ("한국어 텍스트", 8),
            ("Tiếng Việt có dấu", 12),
            ("x² ½ → “curly” …", 11),
        ] {
            assert_eq!(count(text), tokens, "{text}");
        }
    }
}
