//! Splits LP text into raw tokens, before keywords are resolved by context
//! (see [`crate::lexer`]).
//!
//! The longest match wins, so `.5` is a number but `.5x` is a name, and `min`
//! is a keyword but `minx` is a name.

use std::ops::Range;

use crate::lexer::{LexerError, Token};
use crate::model::{SOSType, Sense};

/// A raw token with its span, and whether a line break separates it from the
/// previous one.
pub(crate) type RawItem<'input> = (Result<Token<'input>, LexerError>, Range<usize>, bool);

/// May start a name.
const START: u8 = 1;
/// May continue a name, directly or after a `-`.
const CONTINUE: u8 = 1 << 1;
/// May follow a `>` inside a name (`ArcFlow%>%[0]`, but not `y>3` or `y>.5`).
const AFTER_GT: u8 = 1 << 2;
const DIGIT: u8 = 1 << 3;

/// The classes of every byte.
static CLASSES: [u8; 256] = classes();

const fn classes() -> [u8; 256] {
    let mut table = [0; 256];
    let mut byte: u8 = 0;
    loop {
        table[byte as usize] = match byte {
            b'a'..=b'z'
            | b'A'..=b'Z'
            | b'_'
            | b'!'
            | b'#'
            | b'$'
            | b'%'
            | b'&'
            | b'('
            | b')'
            | b','
            | b';'
            | b'?'
            | b'@'
            | b'{'
            | b'}'
            | b'~'
            | b'\''
            | b'['
            | b']' => START | CONTINUE | AFTER_GT,
            b'0'..=b'9' => CONTINUE | DIGIT,
            b'.' => START | CONTINUE,
            b'|' => CONTINUE | AFTER_GT,
            _ => 0,
        };
        if byte == u8::MAX {
            return table;
        }
        byte += 1;
    }
}

/// Section headers of two words, separated by blanks. The flag allows a
/// trailing `s`. A header listed first wins over a shorter one.
const HEADERS: &[(&str, &str, bool, Token<'static>)] = &[
    ("subject", "to", false, Token::SubjectTo),
    ("such", "that", false, Token::SubjectTo),
    ("lazy", "constraints", false, Token::LazyConstraints),
    ("user", "cuts", false, Token::UserCuts),
    ("general", "constraint", true, Token::GeneralConstraints),
    ("general", "constr", true, Token::GeneralConstraints),
    ("gen", "cons", false, Token::GeneralConstraints),
];

/// The one-word keywords starting with `initial` (lower case).
const fn keywords(initial: u8) -> &'static [(&'static str, Token<'static>)] {
    match initial {
        b'b' => &[
            ("bound", Token::Bounds),
            ("bounds", Token::Bounds),
            ("bin", Token::Binaries),
            ("binary", Token::Binaries),
            ("binaries", Token::Binaries),
        ],
        b'e' => &[("end", Token::End)],
        b'f' => &[("free", Token::Free)],
        b'g' => &[
            ("gen", Token::Generals),
            ("general", Token::Generals),
            ("generals", Token::Generals),
            ("genconstr", Token::GeneralConstraints),
            ("genconstrs", Token::GeneralConstraints),
        ],
        b'i' => &[
            ("inf", Token::Infinity(f64::INFINITY)),
            ("infinity", Token::Infinity(f64::INFINITY)),
            ("integer", Token::Integers),
            ("integers", Token::Integers),
        ],
        b'm' => &[
            ("min", Token::SenseKw(Sense::Minimize)),
            ("minimize", Token::SenseKw(Sense::Minimize)),
            ("minimise", Token::SenseKw(Sense::Minimize)),
            ("minimum", Token::SenseKw(Sense::Minimize)),
            ("max", Token::SenseKw(Sense::Maximize)),
            ("maximize", Token::SenseKw(Sense::Maximize)),
            ("maximise", Token::SenseKw(Sense::Maximize)),
            ("maximum", Token::SenseKw(Sense::Maximize)),
            ("multi-objective", Token::MultiObjectives),
            ("multi-objectives", Token::MultiObjectives),
        ],
        b's' => &[
            ("st", Token::SubjectTo),
            ("s.t.", Token::SubjectTo),
            ("s1", Token::SosType(SOSType::S1)),
            ("s2", Token::SosType(SOSType::S2)),
            ("sos", Token::Sos),
            ("semi", Token::SemiContinuous),
            ("semis", Token::SemiContinuous),
            ("semi-continuous", Token::SemiContinuous),
        ],
        _ => &[],
    }
}

/// Whether the byte at `at` exists and has any of `classes`.
#[inline]
fn has(bytes: &[u8], at: usize, classes: u8) -> bool {
    bytes.get(at).is_some_and(|&byte| CLASSES[byte as usize] & classes != 0)
}

/// The first index from `at` whose byte is not a digit.
#[inline]
fn skip_digits(bytes: &[u8], mut at: usize) -> usize {
    while has(bytes, at, DIGIT) {
        at += 1;
    }
    at
}

/// End of the name starting at `start`. A `-` or `>` belongs to the name only
/// when a suitable character follows it.
#[inline]
fn name_end(bytes: &[u8], start: usize) -> usize {
    debug_assert!(has(bytes, start, START), "a name must begin with a name character");
    let mut at = start + 1;
    loop {
        if has(bytes, at, CONTINUE) {
            at += 1;
        } else if (bytes.get(at) == Some(&b'-') && has(bytes, at + 1, CONTINUE))
            || (bytes.get(at) == Some(&b'>') && has(bytes, at + 1, AFTER_GT))
        {
            at += 2;
        } else {
            return at;
        }
    }
}

/// End of the number starting at `start` (`42`, `3.`, `.5`, `1.5e-3`), or
/// `start` when there is none.
#[inline]
fn number_end(bytes: &[u8], start: usize) -> usize {
    let mut end = skip_digits(bytes, start);
    if bytes.get(end) == Some(&b'.') {
        let fraction_end = skip_digits(bytes, end + 1);
        if end == start && fraction_end == end + 1 {
            return start; // A lone `.` is a name.
        }
        end = fraction_end;
    }
    if end > start && matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let exponent = end + 1 + sign;
        if has(bytes, exponent, DIGIT) {
            end = skip_digits(bytes, exponent);
        }
    }
    end
}

/// End of the comment opened by the `\` at `start`: a block `\* ... *\`, or the
/// rest of the line. An unterminated block opener is an empty comment.
fn comment_end(bytes: &[u8], start: usize) -> usize {
    debug_assert_eq!(bytes[start], b'\\', "a comment starts with a backslash");
    let rest = &bytes[start + 1..];
    if rest.first() == Some(&b'*') {
        let close = rest[1..].windows(2).position(|pair| pair == b"*\\");
        return close.map_or(start + 1, |offset| start + 2 + offset + 2);
    }
    rest.iter().position(|&byte| byte == b'\n').map_or(bytes.len(), |offset| start + 1 + offset)
}

/// The keyword or identifier spelled by `input[start..end]`, and where it ends:
/// a two-word header reaches past the first word.
#[inline]
fn word(input: &str, start: usize, end: usize) -> (Token<'_>, usize) {
    let bytes = input.as_bytes();
    let name = &input[start..end];
    let initial = bytes[start].to_ascii_lowercase();
    if matches!(bytes.get(end), Some(b' ' | b'\t')) && matches!(initial, b's' | b'l' | b'u' | b'g') {
        for (first, second, plural, token) in HEADERS {
            if name.eq_ignore_ascii_case(first)
                && let Some(header_end) = second_word_end(bytes, end, second.as_bytes(), *plural)
            {
                return (token.clone(), header_end);
            }
        }
    }
    let keyword = keywords(initial).iter().find(|(spelling, _)| name.eq_ignore_ascii_case(spelling));
    (keyword.map_or(Token::Identifier(name), |(_, token)| token.clone()), end)
}

/// End of `second` after the blanks at `at`, if it is there.
fn second_word_end(bytes: &[u8], mut at: usize, second: &[u8], plural: bool) -> Option<usize> {
    while matches!(bytes.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    let end = at + second.len();
    if !bytes.get(at..end)?.eq_ignore_ascii_case(second) {
        return None;
    }
    Some(end + usize::from(plural && matches!(bytes.get(end), Some(b's' | b'S'))))
}

/// The operator at the start of `bytes` and its length.
#[inline]
const fn operator(bytes: &[u8]) -> Option<(Token<'static>, usize)> {
    Some(match bytes {
        [b'<', b'=', ..] | [b'=', b'<', ..] => (Token::Lte, 2),
        [b'>', b'=', ..] | [b'=', b'>', ..] => (Token::Gte, 2),
        [b'-', b'>', ..] => (Token::Implies, 2),
        [b':', b':', ..] => (Token::DoubleColon, 2),
        [b'<', ..] => (Token::Lt, 1),
        [b'>', ..] => (Token::Gt, 1),
        [b'=', ..] => (Token::Eq, 1),
        [b'+', ..] => (Token::Plus, 1),
        [b'-', ..] => (Token::Minus, 1),
        [b':', ..] => (Token::Colon, 1),
        [b'^', ..] => (Token::Caret, 1),
        [b'*', ..] => (Token::Star, 1),
        [b'/', ..] => (Token::Slash, 1),
        _ => return None,
    })
}

/// Scan the next token from byte `position`, skipping blanks, line breaks and
/// comments, and move `position` past it. `None` at the end of the input.
///
/// Text that starts no token yields a [`LexerError`] spanning one character.
pub(crate) fn scan<'input>(input: &'input str, position: &mut usize) -> Option<RawItem<'input>> {
    debug_assert!(input.is_char_boundary(*position), "scanning must start on a character boundary");
    let bytes = input.as_bytes();
    let mut start = *position;
    let mut newline_before = false;
    let first = loop {
        match bytes.get(start) {
            Some(b' ' | b'\t' | b'\r') => start += 1,
            Some(b'\n') => {
                start += 1;
                newline_before = true;
            }
            Some(b'\\') => {
                let end = comment_end(bytes, start);
                newline_before |= bytes[start..end].contains(&b'\n');
                start = end;
            }
            Some(&byte) => break byte,
            None => {
                *position = start;
                return None;
            }
        }
    };

    let number_end = if has(bytes, start, DIGIT) || first == b'.' { number_end(bytes, start) } else { start };
    let name_end = if has(bytes, start, START) { name_end(bytes, start) } else { start };
    let (token, end) = if name_end > number_end {
        match &bytes[start..name_end] {
            b"[" => (Ok(Token::LBracket), name_end),
            b"]" => (Ok(Token::RBracket), name_end),
            _ => {
                let (token, end) = word(input, start, name_end);
                (Ok(token), end)
            }
        }
    } else if number_end > start {
        (parse_number(&input[start..number_end], start), number_end)
    } else if let Some((token, length)) = operator(&bytes[start..]) {
        (Ok(token), start + length)
    } else {
        let length = input[start..].chars().next().map_or(1, char::len_utf8);
        (Err(LexerError::default()), start + length)
    };
    debug_assert!(end > start, "a token is never empty");
    *position = end;
    Some((token, start..end, newline_before))
}

/// Parse text that [`number_end`] accepted.
fn parse_number(text: &str, position: usize) -> Result<Token<'static>, LexerError> {
    match text.parse::<f64>() {
        Ok(value) => {
            debug_assert!(!value.is_nan(), "a numeric literal is never NaN: '{text}'");
            Ok(Token::Number(value))
        }
        Err(error) => {
            debug_assert!(false, "scanned '{text}' as a number but it does not parse: {error}");
            Err(LexerError { position, message: Some(format!("malformed number '{text}'")) })
        }
    }
}
