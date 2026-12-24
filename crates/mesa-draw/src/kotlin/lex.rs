//! Splits Kotlin into words and signs. The ends of lines matter there, and strings hold code.

use super::ast::Name;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Word(Name),
    /// A string: its words, and the code between them.
    Text(Vec<Part>),
    Char(char),
    Int(i64),
    Float(f64),
    Sign(&'static str),
    End,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Words(String),
    /// Code in a string, and the line it is on.
    Code(String, u32),
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
    /// It is the first one on its line.
    pub first: bool,
    /// Nothing stands between it and the one before.
    pub glued: bool,
}

/// Longer signs come first.
const SIGNS: [&str; 50] = [
    "...", "===", "!==", "..<", "?.", "?:", "!!", "::", "->", "==", "!=", "<=", ">=", "&&", "||",
    "+=", "-=", "*=", "/=", "%=", "++", "--", "..", "(", ")", "{", "}", "[", "]", "<", ">", "=",
    "+", "-", "*", "/", "%", "!", "&", "|", ".", ",", ";", ":", "?", "@", "#", "$", "~", "\\",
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

    fn skip(&mut self, count: usize) {
        for _ in 0..count {
            self.next();
        }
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
            'b' => '\u{8}',
            'u' => {
                let code = self.code_of_letter(0)?;
                self.skip(4);
                // A letter such as an emoji is written as two halves.
                let half = |code: u32, from: u32| (from..from + 0x400).contains(&code);
                let next = if self.rest().starts_with("\\u") {
                    self.code_of_letter(2)
                } else {
                    None
                };
                match next.filter(|next| half(code, 0xd800) && half(*next, 0xdc00)) {
                    Some(next) => {
                        self.skip(6);
                        char::from_u32(0x10000 + ((code - 0xd800) << 10) + (next - 0xdc00))
                    }
                    None => char::from_u32(code),
                }
                .unwrap_or('\u{fffd}')
            }
            other => other,
        })
    }

    fn code_of_letter(&self, ahead: usize) -> Option<u32> {
        let at = self.at + ahead;
        u32::from_str_radix(self.text.get(at..at + 4)?, 16).ok()
    }

    /// The code of `${…}`, from after the first bracket to behind the last.
    fn code(&mut self) -> String {
        let from = self.at;
        let mut deep = 1;
        while let Some(c) = self.next() {
            match c {
                '{' => deep += 1,
                '}' => {
                    deep -= 1;
                    if deep == 0 {
                        return self.text[from..self.at - 1].to_owned();
                    }
                }
                '"' => {
                    self.string();
                }
                '\'' => {
                    self.next();
                    self.take_while(|c| c != '\'' && c != '\n');
                    self.next();
                }
                _ => {}
            }
        }
        self.text[from..].to_owned()
    }

    /// The rest of a string after its first quote.
    fn string(&mut self) -> Vec<Part> {
        let long = self.rest().starts_with("\"\"");
        if long {
            self.skip(2);
            // `"""` begins here. An empty string ends at once.
        }
        if long && !self.text[..self.at].ends_with("\"\"\"") {
            return Vec::new();
        }
        let mut parts = Vec::new();
        let mut words = String::new();
        loop {
            if long && self.rest().starts_with("\"\"\"") {
                self.skip(3);
                // More quotes before the end belong to the words.
                while self.peek() == Some('"') {
                    self.next();
                    words.push('"');
                }
                break;
            }
            let Some(c) = self.next() else {
                break;
            };
            let after = self.peek();
            match c {
                '"' if !long => break,
                '\\' if !long => words.extend(self.escape()),
                '$' if after == Some('{') => {
                    self.next();
                    let line = self.line;
                    push_words(&mut parts, &mut words);
                    let code = self.code();
                    parts.push(Part::Code(code, line));
                }
                '$' if after.is_some_and(|c| c.is_alphabetic() || c == '_') => {
                    let line = self.line;
                    push_words(&mut parts, &mut words);
                    let name = self.take_while(is_word).to_owned();
                    parts.push(Part::Code(name, line));
                }
                other => words.push(other),
            }
        }
        push_words(&mut parts, &mut words);
        parts
    }

    fn number(&mut self) -> Tok {
        for (mark, base) in [("0x", 16), ("0X", 16), ("0b", 2)] {
            if self.rest().starts_with(mark) {
                self.skip(2);
                let digits = self.take_while(|c| c.is_digit(base) || c == '_');
                let digits = digits.replace('_', "");
                self.take_while(|c| matches!(c, 'u' | 'U' | 'L'));
                return Tok::Int(u64::from_str_radix(&digits, base).unwrap_or(0) as i64);
            }
        }
        let is_digit = |c: char| c.is_ascii_digit() || c == '_';
        let mut digits = self.take_while(is_digit).to_owned();
        let mut whole = true;
        let after_dot = self.rest().strip_prefix('.');
        if after_dot.is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit())) {
            whole = false;
            self.next();
            digits.push('.');
            digits.push_str(self.take_while(is_digit));
        }
        let rest = self.rest();
        if rest.starts_with(['e', 'E'])
            && rest[1..].starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+')
        {
            whole = false;
            digits.push('e');
            self.skip(1);
            digits.push_str(self.take_while(|c| c.is_ascii_digit() || c == '-' || c == '+'));
        }
        let suffix = self.take_while(|c| matches!(c, 'f' | 'F' | 'L' | 'u' | 'U'));
        whole &= !suffix.starts_with(['f', 'F']);
        let digits = digits.replace('_', "");
        if whole {
            Tok::Int(digits.parse::<u64>().unwrap_or(0) as i64)
        } else {
            Tok::Float(digits.parse().unwrap_or(0.0))
        }
    }
}

fn push_words(parts: &mut Vec<Part>, words: &mut String) {
    if !words.is_empty() {
        parts.push(Part::Words(std::mem::take(words)));
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// All words and signs of `text`, with an `End` as the last.
pub fn tokens(text: &str, line: u32) -> Vec<Token> {
    let mut reader = Reader { text, at: 0, line };
    let mut all = Vec::new();
    let mut last_line = 0;
    loop {
        let before = reader.at;
        reader.space();
        let (line, glued) = (reader.line, reader.at == before);
        let first = line != last_line;
        let mut push = |tok| {
            all.push(Token {
                tok,
                line,
                first,
                glued,
            });
        };
        let Some(c) = reader.peek() else {
            push(Tok::End);
            return all;
        };
        let rest = reader.rest();
        let starts_number = rest
            .strip_prefix('.')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
        if c == '"' {
            reader.next();
            push(Tok::Text(reader.string()));
        } else if c == '\'' {
            reader.next();
            let c = match reader.next() {
                Some('\\') => reader.escape(),
                other => other,
            };
            reader.next();
            push(Tok::Char(c.unwrap_or(' ')));
        } else if c == '`' {
            reader.next();
            let word = reader.take_while(|c| c != '`').into();
            reader.next();
            push(Tok::Word(word));
        } else if c.is_ascii_digit() || starts_number {
            push(reader.number());
        } else if is_word(c) {
            push(Tok::Word(reader.take_while(is_word).into()));
        } else if let Some(sign) = SIGNS.iter().find(|sign| rest.starts_with(**sign)) {
            reader.skip(sign.len());
            push(Tok::Sign(sign));
        } else {
            reader.next();
        }
        last_line = reader.line;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str) -> Vec<Tok> {
        let all = tokens(text, 1).into_iter().map(|token| token.tok);
        all.take_while(|tok| *tok != Tok::End).collect()
    }

    #[test]
    fn numbers_words_and_signs() {
        let word = |w: &str| Tok::Word(w.into());
        assert_eq!(
            all("16.dp 1.5f 0xFF00L 1_000 .5f 1..2 a?.b `in` 'x' // no\n/* /* */ */ !="),
            [
                Tok::Int(16),
                Tok::Sign("."),
                word("dp"),
                Tok::Float(1.5),
                Tok::Int(0xff00),
                Tok::Int(1000),
                Tok::Float(0.5),
                Tok::Int(1),
                Tok::Sign(".."),
                Tok::Int(2),
                word("a"),
                Tok::Sign("?."),
                word("b"),
                word("in"),
                Tok::Char('x'),
                Tok::Sign("!="),
            ]
        );
    }

    #[test]
    fn strings_hold_code() {
        let words = |w: &str| Part::Words(w.to_owned());
        let code = |c: &str| Part::Code(c.to_owned(), 1);
        assert_eq!(
            all(r#""a $b ${c["}"]} d\n" "" """x"y $z""""#),
            [
                Tok::Text(vec![
                    words("a "),
                    code("b"),
                    words(" "),
                    code(r#"c["}"]"#),
                    words(" d\n")
                ]),
                Tok::Text(vec![]),
                Tok::Text(vec![words("x\"y "), code("z")]),
            ]
        );
    }
}
