//! Splits source text into words and signs. Rust and Kotlin are close enough to share this.

use std::rc::Rc;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Word(Rc<str>),
    /// The words of a string, with its escapes resolved.
    Text(Rc<str>),
    Char(char),
    Int(i64),
    Float(f64),
    /// `'a`, a lifetime or a label.
    Life(Rc<str>),
    Sign(&'static str),
    End,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
}

/// Longer signs come first.
const SIGNS: [&str; 52] = [
    "..=", "...", "<<=", ">>=", "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=",
    "*=", "/=", "%=", "^=", "|=", "&=", "..", "<<", ">>", "(", ")", "{", "}", "[", "]", "<", ">",
    "=", "+", "-", "*", "/", "%", "^", "!", "&", "|", ".", ",", ";", ":", "#", "$", "?", "@", "~",
    "\\",
];

struct Reader<'a> {
    text: &'a str,
    at: usize,
    line: u32,
}

impl Reader<'_> {
    fn rest(&self) -> &str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn skip(&mut self, bytes: usize) {
        let part = &self.text[self.at..self.at + bytes];
        self.line += part.matches('\n').count() as u32;
        self.at += bytes;
    }

    fn take_while(&mut self, wanted: impl Fn(char) -> bool) -> &str {
        let from = self.at;
        while self.peek().is_some_and(&wanted) {
            self.next();
        }
        &self.text[from..self.at]
    }

    /// Spaces and comments.
    fn space(&mut self) {
        loop {
            self.take_while(char::is_whitespace);
            if self.rest().starts_with("//") {
                self.take_while(|c| c != '\n');
            } else if self.rest().starts_with("/*") {
                let mut deep = 0;
                loop {
                    if self.rest().starts_with("/*") {
                        deep += 1;
                        self.skip(2);
                    } else if self.rest().starts_with("*/") {
                        deep -= 1;
                        self.skip(2);
                        if deep == 0 {
                            break;
                        }
                    } else if self.next().is_none() {
                        break;
                    }
                }
            } else {
                return;
            }
        }
    }

    fn escape(&mut self) -> Option<char> {
        Some(match self.next()? {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            '0' => '\0',
            'x' => {
                let hex = self.text.get(self.at..self.at + 2)?;
                let code = u32::from_str_radix(hex, 16).ok()?;
                self.skip(2);
                char::from_u32(code)?
            }
            'u' => {
                self.next();
                let hex: String = self.take_while(|c| c != '}').to_owned();
                self.next();
                char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?
            }
            other => other,
        })
    }

    /// The rest of a string after its opening quote.
    fn string(&mut self) -> String {
        let mut all = String::new();
        while let Some(c) = self.next() {
            match c {
                '"' => break,
                '\\' if self.peek() == Some('\n') => {
                    self.take_while(char::is_whitespace);
                }
                '\\' => all.extend(self.escape()),
                other => all.push(other),
            }
        }
        all
    }

    /// `r"…"` and `r#"…"#`, from the first `#` or quote on.
    fn raw_string(&mut self) -> String {
        let marks = self.take_while(|c| c == '#').len();
        self.next();
        let end = format!("\"{}", "#".repeat(marks));
        let length = self.rest().find(&end).unwrap_or(self.rest().len());
        let all = self.rest()[..length].to_owned();
        self.skip(length);
        self.skip(end.len().min(self.rest().len()));
        all
    }

    fn number(&mut self) -> Tok {
        let rest = self.rest();
        for (mark, base) in [("0x", 16), ("0b", 2), ("0o", 8)] {
            if rest.starts_with(mark) {
                self.skip(2);
                let digits: String = self
                    .take_while(|c| c.is_ascii_alphanumeric() || c == '_')
                    .replace('_', "");
                let clean = digits.split(['u', 'i', 'L']).next().unwrap_or("0");
                return Tok::Int(u64::from_str_radix(clean, base).unwrap_or(0) as i64);
            }
        }
        let mut digits = self
            .take_while(|c| c.is_ascii_digit() || c == '_')
            .to_owned();
        let mut whole = true;
        let after_dot = self.rest().strip_prefix('.').and_then(|r| r.chars().next());
        if self.peek() == Some('.')
            && !after_dot.is_some_and(|c| c == '.' || c == '_' || c.is_alphabetic())
        {
            whole = false;
            self.next();
            digits.push('.');
            digits.push_str(self.take_while(|c| c.is_ascii_digit() || c == '_'));
        }
        if self.rest().starts_with(['e', 'E'])
            && self.rest()[1..].starts_with(|c: char| c.is_ascii_digit() || c == '-')
        {
            whole = false;
            digits.push('e');
            self.next();
            digits.push_str(self.take_while(|c| c.is_ascii_digit() || c == '-'));
        }
        let suffix = self.take_while(|c| c.is_ascii_alphanumeric() || c == '_');
        if matches!(suffix, "f32" | "f64" | "f" | "F" | "_f32" | "_f64") {
            whole = false;
        }
        let digits = digits.replace('_', "");
        if whole {
            Tok::Int(digits.parse::<u64>().unwrap_or(0) as i64)
        } else {
            Tok::Float(digits.trim_end_matches('.').parse().unwrap_or(0.0))
        }
    }

    fn quote(&mut self) -> Tok {
        // After the first `'`: a character, or the name of a lifetime.
        let mut ahead = self.rest().chars();
        let (first, second) = (ahead.next(), ahead.next());
        if first == Some('\\') {
            self.next();
            let c = self.escape().unwrap_or(' ');
            self.next();
            return Tok::Char(c);
        }
        if second == Some('\'') {
            self.next();
            self.next();
            return Tok::Char(first.unwrap_or(' '));
        }
        Tok::Life(self.take_while(is_word).into())
    }
}

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn last_is_dot(all: &[Token]) -> bool {
    matches!(
        all.last(),
        Some(Token {
            tok: Tok::Sign("."),
            ..
        })
    )
}

/// All words and signs of `text`, with an `End` as the last.
pub fn tokens(text: &str) -> Vec<Token> {
    let mut reader = Reader {
        text,
        at: 0,
        line: 1,
    };
    let mut all = Vec::new();
    loop {
        reader.space();
        let line = reader.line;
        let Some(c) = reader.peek() else {
            all.push(Token {
                tok: Tok::End,
                line,
            });
            return all;
        };
        let rest = reader.rest();
        let raw = rest.starts_with("r\"") || rest.starts_with("r#\"") || rest.starts_with("r##\"");
        let tok = if raw {
            reader.next();
            Tok::Text(reader.raw_string().into())
        } else if rest.starts_with("br\"") || rest.starts_with("br#\"") {
            reader.skip(2);
            Tok::Text(reader.raw_string().into())
        } else if rest.starts_with("b\"") {
            reader.skip(2);
            Tok::Text(reader.string().into())
        } else if rest.starts_with("b'") {
            reader.skip(2);
            reader.quote()
        } else if rest.starts_with("r#") {
            reader.skip(2);
            Tok::Word(reader.take_while(is_word).into())
        } else if c == '"' {
            reader.next();
            Tok::Text(reader.string().into())
        } else if c == '\'' {
            reader.next();
            reader.quote()
        } else if c.is_ascii_digit() && last_is_dot(&all) {
            // `pair.0.1`
            let digits = reader.take_while(|c| c.is_ascii_digit());
            Tok::Int(digits.parse().unwrap_or(0))
        } else if c.is_ascii_digit() {
            reader.number()
        } else if is_word(c) {
            Tok::Word(reader.take_while(is_word).into())
        } else if let Some(sign) = SIGNS.iter().find(|sign| rest.starts_with(**sign)) {
            reader.skip(sign.len());
            Tok::Sign(sign)
        } else {
            reader.next();
            continue;
        };
        all.push(Token { tok, line });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_numbers_and_strings() {
        let all: Vec<Tok> =
            tokens("let x = 1.5e3 + 0xff; // no\n\"a\\n\" r#\"b\"c\"# 'd' 'e: 1..2 x.0")
                .into_iter()
                .map(|token| token.tok)
                .collect();
        let word = |w: &str| Tok::Word(w.into());
        assert_eq!(
            all,
            [
                word("let"),
                word("x"),
                Tok::Sign("="),
                Tok::Float(1500.0),
                Tok::Sign("+"),
                Tok::Int(255),
                Tok::Sign(";"),
                Tok::Text("a\n".into()),
                Tok::Text("b\"c".into()),
                Tok::Char('d'),
                Tok::Life("e".into()),
                Tok::Sign(":"),
                Tok::Int(1),
                Tok::Sign(".."),
                Tok::Int(2),
                word("x"),
                Tok::Sign("."),
                Tok::Int(0),
                Tok::End,
            ]
        );
    }
}
