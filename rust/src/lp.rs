//! The LP grammar, by recursive descent.
//!
//! ```text
//! problem   = SENSE [MULTI] objective* SUBJECT-TO row* section* [END]
//! section   = BOUNDS bound* | SOS set* | (LAZY | CUTS | GENERAL-CONSTRAINTS) row*
//!           | (GENERALS | INTEGERS | BINARIES | SEMI-CONTINUOUS) name*
//! objective = name ":" | name | number | "=" | sign | quadratic
//! row       = name (":" | "::") | name | number | compare | "->" | sign | quadratic
//! quadratic = "[" | "]" | "^" | "*" | "/"
//! bound     = name FREE | name (le | ge | "=") value | value "=" name
//!           | value le name [le value] | value ge name [ge value]
//! set       = name ":" SOS-TYPE "::" | SOS-TYPE "::" | name ":" value
//! value     = [sign] number
//! ```
//!
//! `le` is `<=` or `<` and `ge` is `>=` or `>`: they are synonyms in bounds,
//! per the CPLEX and Gurobi specifications.
//!
//! Objective and row bodies are collected as flat element lists and assembled
//! afterwards, because entry boundaries (a trailing constant or a coefficient
//! of the next objective's name) need unbounded lookahead. See
//! [`crate::assemble`].

use lalrpop_util::ParseError;

use crate::assemble::{
    Elem, SpannedElem, assemble_constraint_sections, assemble_general_constraints, assemble_objectives, assemble_sos, unnamed_sos_header,
};
use crate::lexer::{LexerError, ParseResult, RawCoefficient, SosEntryKind, Spanned, Token};
use crate::model::{ComparisonOp, VariableType};

type SyntaxError<'input> = ParseError<usize, Token<'input>, LexerError>;
type Syntax<'input, T> = Result<T, SyntaxError<'input>>;

/// Every terminal as error messages show it, in the order they list them.
const TERMINALS: &[&str] = &[
    "sense",
    "multi-objectives",
    "subject to",
    "lazy constraints",
    "user cuts",
    "general constraints",
    "bounds",
    "generals",
    "integers",
    "binaries",
    "semi-continuous",
    "sos",
    "end",
    "free",
    "sos_type",
    "infinity",
    "number",
    "identifier",
    "<=",
    ">=",
    "<",
    ">",
    "=",
    "+",
    "-",
    ":",
    "::",
    "->",
    "[",
    "]",
    "^",
    "*",
    "/",
];

/// Terminals that end a section.
const SECTION_END: &[&str] = &[
    "lazy constraints",
    "user cuts",
    "general constraints",
    "bounds",
    "generals",
    "integers",
    "binaries",
    "semi-continuous",
    "sos",
    "end",
];
const NAME: &[&str] = &["identifier"];
const NUMBER: &[&str] = &["infinity", "number"];
const SIGN: &[&str] = &["+", "-"];
const COMPARE: &[&str] = &["<=", ">=", "<", ">", "="];
const QUADRATIC: &[&str] = &["[", "]", "^", "*", "/"];

/// Parser for a whole LP file, driven by a [`Lexer`](crate::lexer::Lexer).
#[derive(Debug, Default)]
pub struct LpProblemParser {}

impl LpProblemParser {
    /// Create a parser.
    #[must_use]
    pub const fn new() -> Self {
        Self {}
    }

    /// Parse a token stream into a [`ParseResult`].
    ///
    /// # Errors
    ///
    /// Returns the parse error for a token stream that is not a valid LP
    /// file, or the lexer's error for input it cannot tokenise.
    pub fn parse<'input, I>(&self, tokens: I) -> Result<ParseResult<'input>, ParseError<usize, Token<'input>, LexerError>>
    where
        I: IntoIterator<Item = Spanned<Token<'input>, usize, LexerError>>,
    {
        let mut parser = Parser { tokens: tokens.into_iter(), token: None, start: 0, end: 0 };
        parser.advance()?;
        parser.problem()
    }
}

/// Which kind of body is being collected.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Body {
    /// Takes `=` (in attributes) but no other comparison, `::` or `->`.
    Objective,
    Rows,
}

struct Parser<'input, I> {
    tokens: I,
    /// The token under the cursor; `None` at the end of the input.
    token: Option<Token<'input>>,
    /// Span of `token`. At the end of the input both are the end of the last token.
    start: usize,
    end: usize,
}

impl<'input, I> Parser<'input, I>
where
    I: Iterator<Item = Spanned<Token<'input>, usize, LexerError>>,
{
    #[inline]
    fn advance(&mut self) -> Syntax<'input, ()> {
        match self.tokens.next() {
            Some(Ok((start, token, end))) => {
                debug_assert!(self.end <= start && start < end, "tokens must be non-empty and in order");
                (self.token, self.start, self.end) = (Some(token), start, end);
            }
            Some(Err(error)) => return Err(ParseError::User { error }),
            None => (self.token, self.start) = (None, self.end),
        }
        Ok(())
    }

    /// The error for the current token where only `expected` could follow.
    #[cold]
    fn unexpected(&mut self, expected: &[&[&str]]) -> SyntaxError<'input> {
        debug_assert!(expected.iter().copied().flatten().all(|name| TERMINALS.contains(name)), "unknown terminal in {expected:?}");
        let expected =
            TERMINALS.iter().filter(|name| expected.iter().any(|set| set.contains(name))).map(|name| format!("\"{name}\"")).collect();
        match self.token.take() {
            Some(token) => ParseError::UnrecognizedToken { token: (self.start, token, self.end), expected },
            None => ParseError::UnrecognizedEof { location: self.end, expected },
        }
    }

    /// Check that a section stops here; `expected` is what could have continued it.
    fn end_section(&mut self, expected: &[&[&str]]) -> Syntax<'input, ()> {
        match self.token {
            None
            | Some(
                Token::LazyConstraints
                | Token::UserCuts
                | Token::GeneralConstraints
                | Token::Bounds
                | Token::Generals
                | Token::Integers
                | Token::Binaries
                | Token::SemiContinuous
                | Token::Sos
                | Token::End,
            ) => Ok(()),
            Some(_) => {
                let expected: Vec<&[&str]> = expected.iter().copied().chain([SECTION_END]).collect();
                Err(self.unexpected(&expected))
            }
        }
    }

    fn problem(&mut self) -> Syntax<'input, ParseResult<'input>> {
        let Some(Token::SenseKw(sense)) = self.token.clone() else {
            return Err(self.unexpected(&[&["sense"]]));
        };
        self.advance()?;
        let multi_objective = matches!(self.token, Some(Token::MultiObjectives));
        if multi_objective {
            self.advance()?;
        }
        let (objective_body, after_name) = self.body(Body::Objective)?;
        if !matches!(self.token, Some(Token::SubjectTo)) {
            let colon: &[&str] = if after_name { &[":"] } else { &[] };
            let multi: &[&str] = if objective_body.is_empty() && !multi_objective { &["multi-objectives"] } else { &[] };
            return Err(self.unexpected(&[&["subject to", "="], NAME, NUMBER, SIGN, QUADRATIC, colon, multi]));
        }
        self.advance()?;
        let rows = self.rows()?;

        let mut parsed = ParseResult {
            sense,
            objectives: Vec::new(),
            constraints: Vec::new(),
            bounds: Vec::new(),
            generals: Vec::new(),
            integers: Vec::new(),
            binaries: Vec::new(),
            semi_continuous: Vec::new(),
            sos: Vec::new(),
            lazy_constraints: Vec::new(),
            user_cuts: Vec::new(),
            warnings: Vec::new(),
        };
        let mut lazy_bodies = Vec::new();
        let mut user_cut_bodies = Vec::new();
        let mut general_bodies = Vec::new();
        while let Some(section) = self.token.take() {
            let section_start = self.start;
            self.advance()?;
            match section {
                Token::Bounds => self.bounds(&mut parsed.bounds)?,
                Token::Generals => self.names(&mut parsed.generals)?,
                Token::Integers => self.names(&mut parsed.integers)?,
                Token::Binaries => self.names(&mut parsed.binaries)?,
                Token::SemiContinuous => self.names(&mut parsed.semi_continuous)?,
                Token::Sos => {
                    let entries = self.sos_entries()?;
                    parsed.sos.extend(assemble_sos(entries, section_start).map_err(user_error)?);
                }
                Token::LazyConstraints => lazy_bodies.push(self.rows()?),
                Token::UserCuts => user_cut_bodies.push(self.rows()?),
                Token::GeneralConstraints => general_bodies.push(self.rows()?),
                Token::End if self.token.is_none() => break,
                Token::End => return Err(self.unexpected(&[])),
                other => unreachable!("every section ends at a section header, not {other:?}"),
            }
        }

        parsed.objectives = assemble_objectives(&objective_body, multi_objective).map_err(user_error)?;
        // The `Subject To`, `Lazy Constraints` and `User Cuts` bodies are
        // assembled together so a generated range name avoids the explicit
        // names of every section.
        let bodies: Vec<&[SpannedElem<'input>]> =
            std::iter::once(&rows).chain(&lazy_bodies).chain(&user_cut_bodies).map(Vec::as_slice).collect();
        let mut assembled = assemble_constraint_sections(&bodies).map_err(user_error)?.into_iter();
        parsed.constraints = assembled.next().unwrap_or_default();
        // General constraints are ordinary (not lazy) constraints of their own kind.
        for body in &general_bodies {
            parsed.constraints.extend(assemble_general_constraints(body).map_err(user_error)?);
        }
        parsed.lazy_constraints = assembled.by_ref().take(lazy_bodies.len()).flatten().collect();
        parsed.user_cuts = assembled.flatten().collect();
        Ok(parsed)
    }

    /// Collect a body up to the first token that cannot belong to it. Also
    /// returns whether it stopped right after a bare name, where a `:` could
    /// still have followed.
    fn body(&mut self, body: Body) -> Syntax<'input, (Vec<SpannedElem<'input>>, bool)> {
        let rows = body == Body::Rows;
        let mut elems = Vec::new();
        let mut after_name = false;
        loop {
            let start = self.start;
            let elem = match self.token {
                Some(Token::Identifier(name)) => {
                    self.advance()?;
                    after_name = !(matches!(self.token, Some(Token::Colon)) || (rows && matches!(self.token, Some(Token::DoubleColon))));
                    if after_name {
                        elems.push((start, Elem::Var(name)));
                    } else {
                        self.advance()?;
                        elems.push((start, Elem::Name(name)));
                    }
                    continue;
                }
                Some(Token::Number(value) | Token::Infinity(value)) => Elem::Num(value),
                Some(Token::Plus) => Elem::Plus,
                Some(Token::Minus) => Elem::Minus,
                Some(Token::LBracket) => Elem::LBracket,
                Some(Token::RBracket) => Elem::RBracket,
                Some(Token::Caret) => Elem::Caret,
                Some(Token::Star) => Elem::Star,
                Some(Token::Slash) => Elem::Slash,
                Some(Token::Eq) => Elem::Op(ComparisonOp::EQ),
                Some(Token::Lte) if rows => Elem::Op(ComparisonOp::LTE),
                Some(Token::Gte) if rows => Elem::Op(ComparisonOp::GTE),
                Some(Token::Lt) if rows => Elem::Op(ComparisonOp::LT),
                Some(Token::Gt) if rows => Elem::Op(ComparisonOp::GT),
                Some(Token::Implies) if rows => Elem::Implies,
                _ => return Ok((elems, after_name)),
            };
            after_name = false;
            elems.push((start, elem));
            self.advance()?;
        }
    }

    /// Collect the body of a constraint section.
    fn rows(&mut self) -> Syntax<'input, Vec<SpannedElem<'input>>> {
        let (elems, after_name) = self.body(Body::Rows)?;
        let colons: &[&str] = if after_name { &[":", "::"] } else { &[] };
        self.end_section(&[NAME, NUMBER, COMPARE, SIGN, QUADRATIC, &["->"], colons])?;
        Ok(elems)
    }

    fn names(&mut self, names: &mut Vec<&'input str>) -> Syntax<'input, ()> {
        while let Some(Token::Identifier(name)) = self.token {
            names.push(name);
            self.advance()?;
        }
        self.end_section(&[NAME])
    }

    /// An optionally signed number; `or` is what else could stand here.
    fn value(&mut self, or: &[&str]) -> Syntax<'input, f64> {
        let (sign, expected): (f64, &[&[&str]]) = match self.token {
            Some(Token::Plus) => (1.0, &[NUMBER]),
            Some(Token::Minus) => (-1.0, &[NUMBER]),
            _ => (1.0, &[NUMBER, SIGN, or]),
        };
        if matches!(self.token, Some(Token::Plus | Token::Minus)) {
            self.advance()?;
        }
        let Some(Token::Number(value) | Token::Infinity(value)) = self.token else {
            return Err(self.unexpected(expected));
        };
        self.advance()?;
        Ok(sign * value)
    }

    fn bounds(&mut self, bounds: &mut Vec<(&'input str, VariableType)>) -> Syntax<'input, ()> {
        // The comparison that could still extend the last bound to a range.
        let mut extension: &[&str] = &[];
        loop {
            match self.token {
                Some(Token::Identifier(name)) => {
                    self.advance()?;
                    bounds.push((name, self.bound_after_name()?));
                    extension = &[];
                }
                Some(Token::Number(_) | Token::Infinity(_) | Token::Plus | Token::Minus) => {
                    let (bound, could_follow) = self.bound_after_value()?;
                    bounds.push(bound);
                    extension = could_follow;
                }
                _ => return self.end_section(&[NAME, NUMBER, SIGN, extension]),
            }
        }
    }

    /// The rest of `x free`, `x >= 5`, `x <= 5` or `x = 5`.
    fn bound_after_name(&mut self) -> Syntax<'input, VariableType> {
        let bound: fn(f64) -> VariableType = match self.token {
            Some(Token::Free) => {
                self.advance()?;
                return Ok(VariableType::Free);
            }
            Some(Token::Gte | Token::Gt) => VariableType::LowerBound,
            Some(Token::Lte | Token::Lt) => VariableType::UpperBound,
            Some(Token::Eq) => |value| VariableType::DoubleBound(value, value),
            _ => return Err(self.unexpected(&[&["free"], COMPARE])),
        };
        self.advance()?;
        Ok(bound(self.value(&[])?))
    }

    /// `0 <= x [<= 5]`, `5 >= x [>= 0]` or `5 = x`, with the comparison that
    /// could still follow.
    fn bound_after_value(&mut self) -> Syntax<'input, ((&'input str, VariableType), &'static [&'static str])> {
        let first = self.value(&[])?;
        let operator = match self.token {
            Some(Token::Lte | Token::Lt) => ComparisonOp::LTE,
            Some(Token::Gte | Token::Gt) => ComparisonOp::GTE,
            Some(Token::Eq) => ComparisonOp::EQ,
            _ => return Err(self.unexpected(&[COMPARE])),
        };
        self.advance()?;
        let Some(Token::Identifier(name)) = self.token else {
            return Err(self.unexpected(&[NAME]));
        };
        self.advance()?;
        Ok(match (operator, &self.token) {
            (ComparisonOp::EQ, _) => ((name, VariableType::DoubleBound(first, first)), &[]),
            (ComparisonOp::LTE, Some(Token::Lte | Token::Lt)) => {
                self.advance()?;
                ((name, VariableType::DoubleBound(first, self.value(&[])?)), &[])
            }
            (ComparisonOp::LTE, _) => ((name, VariableType::LowerBound(first)), &["<=", "<"]),
            (_, Some(Token::Gte | Token::Gt)) => {
                self.advance()?;
                ((name, VariableType::DoubleBound(self.value(&[])?, first)), &[])
            }
            _ => ((name, VariableType::UpperBound(first)), &[">=", ">"]),
        })
    }

    /// The set headers and weights of an `SOS` section, with their positions.
    fn sos_entries(&mut self) -> Syntax<'input, Vec<(usize, SosEntryKind<'input>)>> {
        let mut entries = Vec::new();
        while let Some(Token::Identifier(name)) = self.token {
            let start = self.start;
            self.advance()?;
            let entry = match self.token {
                // Unnamed header (CPLEX): "S1::" or "S2::"; named `SOS<n>` later.
                Some(Token::DoubleColon) => {
                    self.advance()?;
                    if !matches!(self.token, Some(Token::Identifier(_))) {
                        self.end_section(&[NAME])?;
                    }
                    unnamed_sos_header(name, start).map_err(user_error)?
                }
                Some(Token::Colon) => {
                    self.advance()?;
                    if let Some(Token::SosType(sos_type)) = self.token {
                        self.advance()?;
                        if !matches!(self.token, Some(Token::DoubleColon)) {
                            return Err(self.unexpected(&[&["::"]]));
                        }
                        self.advance()?;
                        SosEntryKind::Header(name, sos_type, start)
                    } else {
                        SosEntryKind::Weight(RawCoefficient { name, value: self.value(&["sos_type"])? })
                    }
                }
                _ => return Err(self.unexpected(&[&[":", "::"]])),
            };
            entries.push((start, entry));
        }
        self.end_section(&[NAME])?;
        Ok(entries)
    }
}

const fn user_error<'input>(error: LexerError) -> SyntaxError<'input> {
    ParseError::User { error }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use crate::LpProblem;

    const SECTIONS: &str = r#""lazy constraints", "user cuts", "general constraints", "bounds", "generals", "integers", "binaries", "semi-continuous", "sos", "end""#;

    /// `{S}` in `expected` stands for the section headers.
    #[test_case("", 0, r#"Unexpected end of input, expected one of: "sense""# ; "empty")]
    #[test_case("min\n<", 4, r#"Unexpected token Lt, expected one of: "multi-objectives", "subject to", "infinity", "number", "identifier", "=", "+", "-", "[", "]", "^", "*", "/""# ; "after sense")]
    #[test_case("min\nx <", 6, r#"Unexpected token Lt, expected one of: "subject to", "infinity", "number", "identifier", "=", "+", "-", ":", "[", "]", "^", "*", "/""# ; "objective")]
    #[test_case("min\nst\nx free", 9, r#"Unexpected token Free, expected one of: {S}, "infinity", "number", "identifier", "<=", ">=", "<", ">", "=", "+", "-", ":", "::", "->", "[", "]", "^", "*", "/""# ; "row")]
    #[test_case("min\nst\nbounds\n*", 14, r#"Unexpected token Star, expected one of: {S}, "infinity", "number", "identifier", "+", "-""# ; "bounds")]
    #[test_case("min\nst\nbounds\nx +", 16, r#"Unexpected token Plus, expected one of: "free", "<=", ">=", "<", ">", "=""# ; "bound operator")]
    #[test_case("min\nst\nbounds\nx <= - x", 21, r#"Unexpected token Identifier("x"), expected one of: "infinity", "number""# ; "signed value")]
    #[test_case("min\nst\nbounds\n3 <= x =", 21, r#"Unexpected token Eq, expected one of: {S}, "infinity", "number", "identifier", "<=", "<", "+", "-""# ; "bound range")]
    #[test_case("min\nst\ngen\n3", 11, r#"Unexpected token Number(3.0), expected one of: {S}, "identifier""# ; "names")]
    #[test_case("min\nst\nsos\nx:", 13, r#"Unexpected end of input, expected one of: "sos_type", "infinity", "number", "+", "-""# ; "sos entry")]
    #[test_case("min\nst\nend\nx", 11, r#"Unexpected token Identifier("x")"# ; "after end")]
    #[test_case("min\nx é", 6, "unrecognised token 'é'" ; "unknown character")]
    fn syntax_errors_say_what_was_expected(input: &str, position: usize, expected: &str) {
        let error = LpProblem::parse(input).expect_err("the input must be rejected");
        let shown = format!("{error:?}");
        let expected = format!("position: {position}, message: {:?}", expected.replace("{S}", SECTIONS));
        assert!(shown.contains(&expected), "expected {expected}\nin {shown}");
    }
}
