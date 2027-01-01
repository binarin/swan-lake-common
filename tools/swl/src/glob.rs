//! Glob patterns as Forgejo matches the names of required checks with them:
//! those of gobwas/glob without separators, so that `*` takes `/` too.

use std::{iter::Peekable, ops::RangeInclusive, str::Chars};

enum Token {
    Char(char),
    /// `?`
    One,
    /// `*`
    Any,
    /// `[abc]`, `[!abc]`, `[a-z]`, `[!a-z]`
    Class {
        negated: bool,
        ranges: Vec<RangeInclusive<char>>,
    },
    /// `{a,b}`
    OneOf(Vec<Vec<Token>>),
}

pub struct Glob(Vec<Token>);

impl Glob {
    /// `None` for a pattern that does not parse, which Forgejo ignores.
    pub fn parse(pattern: &str) -> Option<Self> {
        sequence(&mut pattern.chars().peekable(), false).map(Glob)
    }

    pub fn matches(&self, text: &str) -> bool {
        let text: Vec<char> = text.chars().collect();
        let mut at = vec![false; text.len() + 1];
        at[0] = true;
        advance(&self.0, &text, at)[text.len()]
    }
}

/// The tokens up to the end, or in braces up to a `,` or `}`.
fn sequence(chars: &mut Peekable<Chars>, in_braces: bool) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    while let Some(c) = chars.next_if(|c| !(in_braces && matches!(c, ',' | '}'))) {
        tokens.push(match c {
            '?' => Token::One,
            '*' => Token::Any,
            '[' => class(chars)?,
            '{' => {
                let mut choices = vec![sequence(chars, true)?];
                while chars.next() == Some(',') {
                    choices.push(sequence(chars, true)?);
                }
                Token::OneOf(choices)
            }
            '\\' => match chars.next() {
                Some(c) => Token::Char(c),
                None => break,
            },
            c => Token::Char(c),
        });
    }
    Some(tokens)
}

/// A class after its `[`: one range, or a list of characters.
fn class(chars: &mut Peekable<Chars>) -> Option<Token> {
    let negated = chars.next_if_eq(&'!').is_some();
    let first = chars.next()?;
    if chars.next_if_eq(&'-').is_some() {
        let range = first..=chars.next()?;
        let closed = chars.next()? == ']' && !range.is_empty();
        return closed.then(|| Token::Class {
            negated,
            ranges: vec![range],
        });
    }
    let mut ranges = Vec::new();
    let mut next = first;
    while next != ']' {
        if next == '\\' {
            next = chars.next()?;
        }
        ranges.push(next..=next);
        next = chars.next()?;
    }
    (!ranges.is_empty()).then_some(Token::Class { negated, ranges })
}

/// The positions in `text` that `tokens` lead to from those in `at`.
fn advance(tokens: &[Token], text: &[char], mut at: Vec<bool>) -> Vec<bool> {
    let over_one = |at: &[bool], takes: &dyn Fn(char) -> bool| {
        let mut next = vec![false; at.len()];
        for (i, c) in text.iter().enumerate() {
            next[i + 1] = at[i] && takes(*c);
        }
        next
    };
    for token in tokens {
        at = match token {
            Token::Char(c) => over_one(&at, &|t| t == *c),
            Token::One => over_one(&at, &|_| true),
            Token::Class { negated, ranges } => {
                over_one(&at, &|t| ranges.iter().any(|r| r.contains(&t)) != *negated)
            }
            Token::Any => {
                let first = at.iter().position(|p| *p).unwrap_or(at.len());
                (0..at.len()).map(|i| i >= first).collect()
            }
            Token::OneOf(choices) => {
                let mut next = vec![false; at.len()];
                for choice in choices {
                    for (i, reached) in advance(choice, text, at.clone()).iter().enumerate() {
                        next[i] |= reached;
                    }
                }
                next
            }
        };
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_matches_as_in_forgejo() {
        for (pattern, yes, no) in [
            (
                "*/ common landing (pull_request)",
                "CI / common landing (pull_request)",
                "CI / common landing (push)",
            ),
            ("*", "a / b / c", "-"),
            ("a**c", "a/b/c", "a/b"),
            ("a?c", "a/c", "ac"),
            ("[ab]x", "bx", "cx"),
            ("[!ab]x", "cx", "ax"),
            ("[a-c]x", "bx", "dx"),
            ("[!a-c]x", "dx", "bx"),
            ("{a,b*}-{c,{d,e}}", "b/b-e", "a/b-e"),
            (r"\*[\]]", "*]", "a]"),
            ("a,b}", "a,b}", "a"),
            ("", "", "a"),
        ] {
            let glob = Glob::parse(pattern).unwrap();
            assert!(glob.matches(yes), "{pattern} {yes}");
            assert!(no == "-" || !glob.matches(no), "{pattern} {no}");
        }
        for broken in ["[", "[]", "[a", "[a-", "[c-a]", "[a-z0-9]"] {
            assert!(Glob::parse(broken).is_none(), "{broken}");
        }
    }
}
