//! Reads Rust with Dioxus' `rsx!`. What it does not know it steps over.

mod items;
mod views;

use std::rc::Rc;

use crate::ast::{
    Arm, Binding, Expr, Function, Item, Kind, Name, Path, Pattern, Piece, Place, Step, Type,
};
use crate::lex::{tokens, Tok, Token};

/// Why a piece of code was not understood, and in which line.
#[derive(Debug, Clone)]
pub struct Unclear {
    pub line: u32,
    pub why: String,
}

type Read<T> = Result<T, Unclear>;

pub struct Parser {
    tokens: Vec<Token>,
    at: usize,
    file: u32,
    /// `if x {` : the brace is not the start of a structure.
    no_struct: bool,
    /// Pieces that were stepped over.
    pub unclear: Vec<Unclear>,
}

/// Everything in one file.
pub fn read(file: u32, text: &str) -> (Vec<Item>, Vec<Unclear>) {
    let mut parser = Parser::new(file, tokens(text));
    let items = parser.items();
    (items, parser.unclear)
}

impl Parser {
    fn new(file: u32, tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            at: 0,
            file,
            no_struct: false,
            unclear: Vec::new(),
        }
    }

    fn tok(&self) -> &Tok {
        &self.tokens[self.at.min(self.tokens.len() - 1)].tok
    }

    fn ahead(&self, by: usize) -> &Tok {
        &self.tokens[(self.at + by).min(self.tokens.len() - 1)].tok
    }

    fn place(&self) -> Place {
        Place {
            file: self.file,
            line: self.tokens[self.at.min(self.tokens.len() - 1)].line,
        }
    }

    /// The line of what was read last.
    fn last_line(&self) -> u32 {
        self.tokens[self.at.saturating_sub(1)].line
    }

    fn step(&mut self) -> Tok {
        let tok = self.tok().clone();
        self.at += 1;
        tok
    }

    fn is(&self, sign: &str) -> bool {
        matches!(self.tok(), Tok::Sign(found) if *found == sign)
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.tok(), Tok::Word(found) if &**found == word)
    }

    fn eat(&mut self, sign: &str) -> bool {
        let found = self.is(sign);
        self.at += usize::from(found);
        found
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.is_word(word);
        self.at += usize::from(found);
        found
    }

    fn want(&mut self, sign: &str) -> Read<()> {
        if self.eat(sign) {
            Ok(())
        } else {
            self.fail(&format!("expected {sign}"))
        }
    }

    fn fail<T>(&self, why: &str) -> Read<T> {
        Err(Unclear {
            line: self.place().line,
            why: format!("{why}, found {:?}", self.tok()),
        })
    }

    fn word(&mut self) -> Read<Name> {
        match self.tok() {
            Tok::Word(word) => {
                let word = word.clone();
                self.at += 1;
                Ok(word)
            }
            _ => self.fail("expected a name"),
        }
    }

    /// Step over `(…)`, `{…}` or `[…]`.
    fn skip_group(&mut self) {
        let mut deep = 0;
        loop {
            match self.step() {
                Tok::Sign("(" | "{" | "[") => deep += 1,
                Tok::Sign(")" | "}" | "]") => {
                    deep -= 1;
                    if deep <= 0 {
                        return;
                    }
                }
                Tok::End => return,
                _ => {}
            }
        }
    }

    /// Step over `<…>`.
    fn skip_angles(&mut self) {
        let mut deep = 0;
        loop {
            match self.step() {
                Tok::Sign("<") => deep += 1,
                Tok::Sign(">") => deep -= 1,
                Tok::Sign(">>") => deep -= 2,
                Tok::End => return,
                _ => {}
            }
            if deep <= 0 {
                return;
            }
        }
    }

    fn comma_list<T>(&mut self, end: &str, one: fn(&mut Self) -> Read<T>) -> Read<Vec<T>> {
        let mut all = Vec::new();
        while !self.eat(end) {
            all.push(one(self)?);
            if !self.eat(",") {
                self.want(end)?;
                break;
            }
        }
        Ok(all)
    }

    // ---- types ----

    fn ty(&mut self) -> Read<Type> {
        while matches!(self.tok(), Tok::Sign("&" | "*" | "&&") | Tok::Life(_))
            || self.is_word("mut")
            || (self.is_word("const") && !matches!(self.ahead(1), Tok::Sign("::")))
            || self.is_word("dyn")
        {
            self.at += 1;
        }
        if self.eat("(") {
            let args = self.comma_list(")", Self::ty)?;
            return Ok(Type {
                name: "(".into(),
                args,
            });
        }
        if self.eat("[") {
            let one = self.ty()?;
            if self.eat(";") {
                self.expr()?;
            }
            self.want("]")?;
            return Ok(Type {
                name: "[".into(),
                args: vec![one],
            });
        }
        if self.eat("!") {
            return Ok(Type::default());
        }
        if self.is("<") {
            // `<T as Trait>::Name`
            self.skip_angles();
            self.want("::")?;
        }
        if self.eat_word("impl") || self.eat_word("for") {
            if self.is("<") {
                self.skip_angles();
            }
            let first = self.ty()?;
            self.bounds()?;
            return Ok(first);
        }
        if self.is_word("unsafe") || self.is_word("extern") {
            self.at += 1;
            if matches!(self.tok(), Tok::Text(_)) {
                self.at += 1;
            }
        }
        self.eat("::");
        let mut name = self.word()?;
        let mut args = Vec::new();
        loop {
            if self.is("::") && matches!(self.ahead(1), Tok::Word(_)) {
                self.at += 1;
                name = self.word()?;
                args.clear();
            } else if self.is("<") || (self.is("::") && *self.ahead(1) == Tok::Sign("<")) {
                self.eat("::");
                args = self.angles()?;
            } else {
                break;
            }
        }
        if matches!(&*name, "Fn" | "FnMut" | "FnOnce" | "fn") {
            if self.eat("(") {
                self.comma_list(")", Self::ty)?;
            }
            args.clear();
            if self.eat("->") {
                args.push(self.ty()?);
            }
            name = "fn".into();
        }
        self.bounds()?;
        Ok(Type { name, args })
    }

    /// `+ Clone + 'static`
    fn bounds(&mut self) -> Read<()> {
        while self.is("+") {
            self.at += 1;
            if matches!(self.tok(), Tok::Life(_)) {
                self.at += 1;
            } else {
                self.eat("?");
                self.ty()?;
            }
        }
        Ok(())
    }

    /// `<A, B>`
    fn angles(&mut self) -> Read<Vec<Type>> {
        self.want("<")?;
        let mut all = Vec::new();
        loop {
            match self.tok() {
                Tok::Sign(">") => {
                    self.at += 1;
                    return Ok(all);
                }
                Tok::Sign(sign @ (">>" | ">=" | ">>=")) => {
                    // One of them belongs to the type around this one.
                    let rest = match *sign {
                        ">>" => ">",
                        ">=" => "=",
                        _ => ">=",
                    };
                    self.tokens[self.at].tok = Tok::Sign(rest);
                    return Ok(all);
                }
                Tok::Sign(",") | Tok::Life(_) => self.at += 1,
                Tok::Int(_) | Tok::Sign("{") => {
                    self.expr()?;
                }
                Tok::Word(_) if *self.ahead(1) == Tok::Sign("=") => self.at += 2,
                _ => all.push(self.ty()?),
            }
        }
    }

    // ---- patterns ----

    fn pattern(&mut self) -> Read<Pattern> {
        self.eat("|");
        let first = self.one_pattern()?;
        if !self.is("|") {
            return Ok(first);
        }
        let mut all = vec![first];
        while self.eat("|") {
            all.push(self.one_pattern()?);
        }
        Ok(Pattern::Or(all))
    }

    fn one_pattern(&mut self) -> Read<Pattern> {
        while matches!(self.tok(), Tok::Sign("&" | "&&"))
            || self.is_word("ref")
            || self.is_word("mut")
        {
            self.at += 1;
        }
        if self.eat("..") {
            return Ok(Pattern::Rest);
        }
        if self.eat("(") {
            let all = self.comma_list(")", Self::pattern)?;
            return Ok(Pattern::Tuple(all));
        }
        if self.eat("[") {
            return Ok(Pattern::List(self.comma_list("]", Self::pattern)?));
        }
        if self.eat("..=") {
            let to = self.pattern_value()?;
            return Ok(Pattern::Range(None, Some(to), true));
        }
        let is_value = matches!(
            self.tok(),
            Tok::Int(_) | Tok::Float(_) | Tok::Char(_) | Tok::Text(_) | Tok::Sign("-")
        ) || self.is_word("true")
            || self.is_word("false");
        if is_value {
            let from = self.pattern_value()?;
            return self.maybe_range(from);
        }
        let place = self.place();
        let path = self.path()?;
        if self.eat("(") {
            let all = self.comma_list(")", Self::pattern)?;
            return Ok(Pattern::Variant(path, all));
        }
        if self.is("{") {
            self.at += 1;
            let mut fields = Vec::new();
            while !self.eat("}") {
                if self.eat("..") {
                    continue;
                }
                self.attributes_skipped();
                while self.eat_word("ref") || self.eat_word("mut") {}
                let name = match self.tok() {
                    Tok::Int(number) => {
                        let name = number.to_string().into();
                        self.at += 1;
                        name
                    }
                    _ => self.word()?,
                };
                let pattern = if self.eat(":") {
                    self.pattern()?
                } else {
                    Pattern::Bind(name.clone(), None)
                };
                fields.push((name, pattern));
                if !self.eat(",") {
                    self.want("}")?;
                    break;
                }
            }
            return Ok(Pattern::Fields(path, fields));
        }
        if self.is("..=") || self.is("..") {
            let from = Expr {
                kind: Kind::Path(path),
                place,
            };
            return self.maybe_range(from);
        }
        if path.words.len() == 1 {
            let name = path.words[0].clone();
            if &*name == "_" {
                return Ok(Pattern::Any);
            }
            if self.eat("@") {
                let inner = self.one_pattern()?;
                return Ok(Pattern::Bind(name, Some(Box::new(inner))));
            }
            if !name.starts_with(char::is_uppercase) {
                return Ok(Pattern::Bind(name, None));
            }
        }
        Ok(Pattern::Path(path))
    }

    fn maybe_range(&mut self, from: Expr) -> Read<Pattern> {
        for (sign, closed) in [("..=", true), ("..", false)] {
            if self.eat(sign) {
                let open = matches!(self.tok(), Tok::Sign("=>" | "," | ")" | "|" | "]"))
                    || self.is_word("if");
                let to = if open {
                    None
                } else {
                    Some(self.pattern_value()?)
                };
                return Ok(Pattern::Range(Some(from), to, closed));
            }
        }
        Ok(match from.kind {
            Kind::Path(path) => Pattern::Path(path),
            _ => Pattern::Value(from),
        })
    }

    fn pattern_value(&mut self) -> Read<Expr> {
        let place = self.place();
        let minus = self.eat("-");
        let kind = match self.step() {
            Tok::Int(n) => Kind::Int(if minus { -n } else { n }),
            Tok::Float(n) => Kind::Float(if minus { -n } else { n }),
            Tok::Char(c) => Kind::Char(c),
            Tok::Text(text) => Kind::Text(text),
            Tok::Word(word) if &*word == "true" => Kind::Bool(true),
            Tok::Word(word) if &*word == "false" => Kind::Bool(false),
            Tok::Word(_) => {
                self.at -= 1;
                Kind::Path(self.path()?)
            }
            _ => return self.fail("expected a value"),
        };
        Ok(Expr { kind, place })
    }

    fn path(&mut self) -> Read<Path> {
        self.eat("::");
        if self.is("<") {
            // `<Type as Trait>::name`
            self.at += 1;
            let ty = self.ty()?;
            while !self.is(">") && *self.tok() != Tok::End {
                self.at += 1;
            }
            self.want(">")?;
            self.want("::")?;
            let name = self.word()?;
            return Ok(Path {
                words: vec![ty.name, name],
                types: Vec::new(),
            });
        }
        let mut path = Path {
            words: vec![self.word()?],
            types: Vec::new(),
        };
        while self.is("::") {
            match self.ahead(1) {
                Tok::Word(_) => {
                    self.at += 1;
                    path.words.push(self.word()?);
                }
                Tok::Sign("<") => {
                    self.at += 1;
                    path.types = self.angles()?;
                }
                _ => break,
            }
        }
        Ok(path)
    }

    // ---- expressions ----

    fn boxed(&mut self) -> Read<Box<Expr>> {
        Ok(Box::new(self.expr()?))
    }

    /// The condition of an `if`, or what a `match` and a `for` look at.
    fn head(&mut self) -> Read<Expr> {
        let before = std::mem::replace(&mut self.no_struct, true);
        let found = self.expr();
        self.no_struct = before;
        found
    }

    /// Inside brackets, structures are allowed again.
    fn free<T>(&mut self, read: impl FnOnce(&mut Self) -> Read<T>) -> Read<T> {
        let before = std::mem::replace(&mut self.no_struct, false);
        let found = read(self);
        self.no_struct = before;
        found
    }

    pub fn expr(&mut self) -> Read<Expr> {
        self.weigh(0)
    }

    fn weigh(&mut self, least: u8) -> Read<Expr> {
        let place = self.place();
        let mut left = if self.is("..") || self.is("..=") {
            let closed = self.step() == Tok::Sign("..=");
            let to = if self.ends_range() {
                None
            } else {
                Some(Box::new(self.weigh(3)?))
            };
            Expr {
                kind: Kind::Range(None, to, closed),
                place,
            }
        } else {
            self.unary()?
        };
        loop {
            let Tok::Sign(sign) = *self.tok() else {
                if self.eat_word("as") {
                    let ty = self.ty()?;
                    left = Expr {
                        kind: Kind::Cast(Box::new(left), ty),
                        place,
                    };
                    continue;
                }
                return Ok(left);
            };
            let weight = match sign {
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=" | "|=" | "&=" | "<<=" | ">>=" => 1,
                ".." | "..=" => 2,
                "||" => 3,
                "&&" => 4,
                "==" | "!=" | "<" | ">" | "<=" | ">=" => 5,
                "|" => 6,
                "^" => 7,
                "&" => 8,
                "<<" => 9,
                ">>" => 9,
                "+" | "-" => 10,
                "*" | "/" | "%" => 11,
                _ => return Ok(left),
            };
            if weight < least {
                return Ok(left);
            }
            self.at += 1;
            let kind = match weight {
                1 => Kind::Assign(sign, Box::new(left), Box::new(self.weigh(1)?)),
                2 => {
                    let to = if self.ends_range() {
                        None
                    } else {
                        Some(Box::new(self.weigh(3)?))
                    };
                    Kind::Range(Some(Box::new(left)), to, sign == "..=")
                }
                _ => Kind::Binary(sign, Box::new(left), Box::new(self.weigh(weight + 1)?)),
            };
            left = Expr { kind, place };
        }
    }

    fn ends_range(&self) -> bool {
        matches!(self.tok(), Tok::Sign(")" | "]" | "}" | "," | ";" | "=>"))
            || (self.no_struct && self.is("{"))
    }

    fn unary(&mut self) -> Read<Expr> {
        let place = self.place();
        let Tok::Sign(sign) = *self.tok() else {
            return self.after();
        };
        let kind = match sign {
            "!" | "-" => {
                self.at += 1;
                Kind::Unary(sign, Box::new(self.unary()?))
            }
            "&" | "&&" | "*" => {
                self.at += 1;
                self.eat_word("mut");
                return self.unary();
            }
            _ => return self.after(),
        };
        Ok(Expr { kind, place })
    }

    /// A value and everything behind it: calls, fields, `?`.
    fn after(&mut self) -> Read<Expr> {
        let place = self.place();
        let mut left = self.value()?;
        loop {
            let kind = if self.eat("?") {
                Kind::Try(Box::new(left))
            } else if self.eat("(") {
                let args = self.free(|p| p.comma_list(")", Self::expr))?;
                Kind::Call(Box::new(left), args)
            } else if self.eat("[") {
                let index = self.free(Self::boxed)?;
                self.want("]")?;
                Kind::Index(Box::new(left), index)
            } else if self.eat(".") {
                let line = self.place();
                match self.step() {
                    Tok::Int(n) => Kind::Field(Box::new(left), n.to_string().into()),
                    Tok::Word(name) if &*name == "await" => {
                        Kind::Method(Box::new(left), name, Vec::new(), Vec::new())
                    }
                    Tok::Word(name) => {
                        let mut types = Vec::new();
                        if self.is("::") {
                            self.at += 1;
                            types = self.angles()?;
                        }
                        if self.eat("(") {
                            let args = self.free(|p| p.comma_list(")", Self::expr))?;
                            left = Expr {
                                kind: Kind::Method(Box::new(left), name, types, args),
                                place: line,
                            };
                            continue;
                        }
                        Kind::Field(Box::new(left), name)
                    }
                    _ => return self.fail("expected a field"),
                }
            } else {
                return Ok(left);
            };
            left = Expr { kind, place };
        }
    }

    fn value(&mut self) -> Read<Expr> {
        let place = self.place();
        let kind = match self.tok().clone() {
            Tok::Int(n) => {
                self.at += 1;
                Kind::Int(n)
            }
            Tok::Float(n) => {
                self.at += 1;
                Kind::Float(n)
            }
            Tok::Char(c) => {
                self.at += 1;
                Kind::Char(c)
            }
            Tok::Text(text) => {
                self.at += 1;
                Kind::Text(text)
            }
            Tok::Life(_) => {
                // The name of a loop.
                self.at += 1;
                self.want(":")?;
                return self.value();
            }
            Tok::Sign("(") => {
                self.at += 1;
                let closed = self.is(")");
                let mut all = self.free(|p| p.tuple())?;
                if all.0.len() == 1 && !all.1 && !closed {
                    return Ok(all.0.remove(0));
                }
                Kind::Tuple(all.0)
            }
            Tok::Sign("[") => {
                self.at += 1;
                self.free(Self::list)?
            }
            Tok::Sign("{") => return self.free(Self::block),
            Tok::Sign("|" | "||") => return self.closure(),
            Tok::Sign("#") => {
                self.attributes_skipped();
                return self.expr();
            }
            Tok::Sign("::" | "<") => return self.named(place),
            Tok::Word(word) => match &*word {
                "true" | "false" => {
                    self.at += 1;
                    Kind::Bool(&*word == "true")
                }
                "if" => return self.condition(),
                "match" => return self.matching(),
                "for" => {
                    self.at += 1;
                    let pattern = self.pattern()?;
                    if !self.eat_word("in") {
                        return self.fail("expected in");
                    }
                    let from = self.head()?;
                    let body = self.free(Self::block)?;
                    Kind::For(Box::new(pattern), Box::new(from), Box::new(body))
                }
                "while" => {
                    self.at += 1;
                    let head = self.head()?;
                    let body = self.free(Self::block)?;
                    Kind::While(Box::new(head), Box::new(body))
                }
                "loop" => {
                    self.at += 1;
                    let body = self.free(Self::block)?;
                    let always = Expr {
                        kind: Kind::Bool(true),
                        place,
                    };
                    Kind::While(Box::new(always), Box::new(body))
                }
                "unsafe" => {
                    self.at += 1;
                    return self.free(Self::block);
                }
                "async" => {
                    self.at += 1;
                    self.eat_word("move");
                    if !self.is("{") {
                        return self.closure();
                    }
                    let body = self.free(Self::block)?;
                    Kind::Later(Rc::new(Function {
                        name: "".into(),
                        params: Vec::new(),
                        result: Type::default(),
                        body: Some(body),
                        script: None,
                        is_part: false,
                        place,
                        end: self.last_line(),
                    }))
                }
                "move" => return self.closure(),
                "let" => {
                    self.at += 1;
                    let pattern = self.pattern()?;
                    self.want("=")?;
                    // `&&` and `||` go on after it.
                    let value = self.weigh(5)?;
                    Kind::Let(Box::new(pattern), Box::new(value))
                }
                "return" => {
                    self.at += 1;
                    Kind::Return(self.maybe_value()?)
                }
                "break" => {
                    self.at += 1;
                    if matches!(self.tok(), Tok::Life(_)) {
                        self.at += 1;
                    }
                    Kind::Break(self.maybe_value()?)
                }
                "continue" => {
                    self.at += 1;
                    if matches!(self.tok(), Tok::Life(_)) {
                        self.at += 1;
                    }
                    Kind::Continue
                }
                _ => return self.named(place),
            },
            _ => return self.fail("expected a value"),
        };
        Ok(Expr { kind, place })
    }

    fn maybe_value(&mut self) -> Read<Option<Box<Expr>>> {
        if matches!(self.tok(), Tok::Sign(";" | "}" | "," | ")")) {
            Ok(None)
        } else {
            self.boxed().map(Some)
        }
    }

    /// The values up to `)`, and whether there was a comma behind the last.
    fn tuple(&mut self) -> Read<(Vec<Expr>, bool)> {
        let mut all = Vec::new();
        let mut comma = false;
        while !self.eat(")") {
            all.push(self.expr()?);
            comma = self.eat(",");
            if !comma {
                self.want(")")?;
                break;
            }
        }
        Ok((all, comma))
    }

    fn list(&mut self) -> Read<Kind> {
        if self.eat("]") {
            return Ok(Kind::List(Vec::new()));
        }
        let first = self.expr()?;
        if self.eat(";") {
            let count = self.boxed()?;
            self.want("]")?;
            return Ok(Kind::Repeat(Box::new(first), count));
        }
        let mut all = vec![first];
        if self.eat(",") {
            all.extend(self.comma_list("]", Self::expr)?);
        } else {
            self.want("]")?;
        }
        Ok(Kind::List(all))
    }

    /// A path, and what follows it: a structure or a macro.
    fn named(&mut self, place: Place) -> Read<Expr> {
        let path = self.path()?;
        if self.is("!") && matches!(self.ahead(1), Tok::Sign("(" | "[" | "{")) {
            self.at += 1;
            return self.call_macro(path.last(), place);
        }
        let is_type = path.last().starts_with(char::is_uppercase);
        if self.is("{") && !self.no_struct && is_type {
            self.at += 1;
            let mut fields = Vec::new();
            let mut base = None;
            while !self.eat("}") {
                if self.eat("..") {
                    base = Some(self.free(Self::boxed)?);
                    continue;
                }
                self.attributes_skipped();
                let line = self.place();
                let name: Name = match self.step() {
                    Tok::Word(word) => word,
                    Tok::Int(n) => n.to_string().into(),
                    _ => return self.fail("expected a field"),
                };
                let value = if self.eat(":") {
                    self.free(Self::expr)?
                } else {
                    word_expr(&name, line)
                };
                fields.push((name, value));
                if !self.eat(",") {
                    self.want("}")?;
                    break;
                }
            }
            return Ok(Expr {
                kind: Kind::Struct(path, fields, base),
                place,
            });
        }
        Ok(Expr {
            kind: Kind::Path(path),
            place,
        })
    }

    fn condition(&mut self) -> Read<Expr> {
        let place = self.place();
        self.at += 1;
        let head = Box::new(self.head()?);
        let then = Box::new(self.free(Self::block)?);
        let other = if self.eat_word("else") {
            let other = if self.is_word("if") {
                self.condition()?
            } else {
                self.free(Self::block)?
            };
            Some(Box::new(other))
        } else {
            None
        };
        Ok(Expr {
            kind: Kind::If(head, then, other),
            place,
        })
    }

    fn matching(&mut self) -> Read<Expr> {
        let place = self.place();
        self.at += 1;
        let head = Box::new(self.head()?);
        self.want("{")?;
        let arms = self.free(Self::arms)?;
        Ok(Expr {
            kind: Kind::Match(head, arms),
            place,
        })
    }

    fn arms(&mut self) -> Read<Vec<Arm>> {
        let mut arms = Vec::new();
        while !self.eat("}") {
            self.attributes_skipped();
            let pattern = self.pattern()?;
            let guard = if self.eat_word("if") {
                Some(self.expr()?)
            } else {
                None
            };
            self.want("=>")?;
            let body = self.expr()?;
            self.eat(",");
            arms.push(Arm {
                pattern,
                guard,
                body,
            });
        }
        Ok(arms)
    }

    fn closure(&mut self) -> Read<Expr> {
        let place = self.place();
        self.eat_word("move");
        let mut params = Vec::new();
        if !self.eat("||") {
            self.want("|")?;
            while !self.eat("|") {
                let pattern = self.one_pattern()?;
                let ty = if self.eat(":") {
                    self.ty()?
                } else {
                    Type::default()
                };
                params.push((pattern, ty));
                if !self.eat(",") {
                    self.want("|")?;
                    break;
                }
            }
        }
        let result = if self.eat("->") {
            self.ty()?
        } else {
            Type::default()
        };
        let body = self.expr()?;
        let function = Function {
            name: "".into(),
            params,
            result,
            body: Some(body),
            script: None,
            is_part: false,
            place,
            end: self.last_line(),
        };
        Ok(Expr {
            kind: Kind::Closure(Rc::new(function)),
            place,
        })
    }

    fn block(&mut self) -> Read<Expr> {
        let place = self.place();
        self.want("{")?;
        let mut steps = Vec::new();
        while !self.eat("}") {
            if self.eat(";") {
                continue;
            }
            self.attributes_skipped();
            if self.is_word("let") {
                steps.push(self.let_step()?);
                continue;
            }
            if self.starts_item() {
                let items = self.item()?;
                steps.extend(items.into_iter().map(Step::Item));
                continue;
            }
            let opens = matches!(self.tok(), Tok::Sign("{") | Tok::Life(_))
                || ["if", "match", "for", "while", "loop", "unsafe"]
                    .iter()
                    .any(|word| self.is_word(word));
            // `if … { }` ends a step without a `;`.
            let from = self.at;
            let mut value = if opens { self.value()? } else { self.expr()? };
            if opens && matches!(self.tok(), Tok::Sign("." | "?")) {
                self.at = from;
                value = self.expr()?;
            }
            if self.is("}") {
                steps.push(Step::Value(value));
            } else {
                if !self.eat(";") && !opens && !matches!(value.kind, Kind::Other(_)) {
                    return self.fail("expected ;");
                }
                steps.push(Step::Do(value));
            }
        }
        Ok(Expr {
            kind: Kind::Block(steps),
            place,
        })
    }

    fn let_step(&mut self) -> Read<Step> {
        self.at += 1;
        let pattern = self.pattern()?;
        let ty = if self.eat(":") {
            Some(self.ty()?)
        } else {
            None
        };
        let value = if self.eat("=") {
            Some(self.expr()?)
        } else {
            None
        };
        let other = if self.eat_word("else") {
            Some(self.block()?)
        } else {
            None
        };
        self.want(";")?;
        Ok(Step::Let(Box::new(Binding {
            pattern,
            ty,
            value,
            other,
        })))
    }

    // ---- macros ----

    fn call_macro(&mut self, name: &str, place: Place) -> Read<Expr> {
        let end = match self.tok() {
            Tok::Sign("(") => ")",
            Tok::Sign("[") => "]",
            _ => "}",
        };
        let kind = match name {
            "rsx" => {
                self.at += 1;
                Kind::View(self.free(|p| p.views(end))?)
            }
            "format" | "concat" | "write" | "writeln" => {
                self.at += 1;
                let mut args = self.free(|p| p.comma_list(end, Self::argument))?;
                let target = name.starts_with("write").then(|| args.remove(0));
                let text = match args.first().map(|arg| &arg.kind) {
                    Some(Kind::Text(text)) => text.clone(),
                    _ => "".into(),
                };
                let line = args.first().map_or(place, |arg| arg.place);
                let mut pieces = self.pieces(&text, line)?;
                if name == "writeln" {
                    pieces.push(Piece::Text("\n".into()));
                }
                args.drain(..args.len().min(1));
                let format = Kind::Format(pieces, args);
                match target {
                    // `write!(f, "…")` adds to the text of `f`.
                    Some(target) => Kind::Method(
                        Box::new(target),
                        "write_str".into(),
                        Vec::new(),
                        vec![Expr {
                            kind: format,
                            place,
                        }],
                    ),
                    None => format,
                }
            }
            "vec" => {
                self.at += 1;
                self.free(|p| {
                    let kind = p.list_until(end)?;
                    Ok(kind)
                })?
            }
            // `use_reactive!(|a| …)`: `a` is there already, outside.
            "use_reactive" => {
                self.at += 1;
                let work = self.free(|p| {
                    let work = p.expr()?;
                    p.eat(",");
                    p.want(end)?;
                    Ok(work)
                })?;
                match work.kind {
                    Kind::Closure(work) => Kind::Closure(Rc::new(Function {
                        params: Vec::new(),
                        ..(*work).clone()
                    })),
                    other => other,
                }
            }
            "matches" => {
                self.at += 1;
                self.free(|p| {
                    let value = p.boxed()?;
                    p.want(",")?;
                    let pattern = p.pattern()?;
                    let guard = if p.eat_word("if") {
                        Some(p.boxed()?)
                    } else {
                        None
                    };
                    p.eat(",");
                    p.want(end)?;
                    Ok(Kind::Matches(value, Box::new(pattern), guard))
                })?
            }
            _ => {
                self.skip_group();
                Kind::Other(name.into())
            }
        };
        Ok(Expr { kind, place })
    }

    /// An argument of `format!`, which can have a name.
    fn argument(&mut self) -> Read<Expr> {
        if matches!(self.tok(), Tok::Word(_)) && *self.ahead(1) == Tok::Sign("=") {
            let place = self.place();
            let name = self.word()?;
            self.at += 1;
            let value = self.boxed()?;
            return Ok(Expr {
                kind: Kind::Let(Box::new(Pattern::Bind(name, None)), value),
                place,
            });
        }
        self.expr()
    }

    fn list_until(&mut self, end: &str) -> Read<Kind> {
        if self.eat(end) {
            return Ok(Kind::List(Vec::new()));
        }
        let first = self.expr()?;
        if self.eat(";") {
            let count = self.boxed()?;
            self.want(end)?;
            return Ok(Kind::Repeat(Box::new(first), count));
        }
        let mut all = vec![first];
        if self.eat(",") {
            while !self.eat(end) {
                all.push(self.expr()?);
                if !self.eat(",") {
                    self.want(end)?;
                    break;
                }
            }
        } else {
            self.want(end)?;
        }
        Ok(Kind::List(all))
    }

    /// `"Version {at + 1} of {count}"` in its pieces.
    fn pieces(&mut self, text: &str, place: Place) -> Read<Vec<Piece>> {
        let mut pieces = Vec::new();
        let mut plain = String::new();
        let mut rest = text;
        while let Some(at) = rest.find(['{', '}']) {
            plain.push_str(&rest[..at]);
            let sign = &rest[at..=at];
            rest = &rest[at + 1..];
            if let Some(after) = rest.strip_prefix(sign) {
                plain.push_str(sign);
                rest = after;
                continue;
            }
            if sign == "}" {
                continue;
            }
            let end = closing(rest);
            let inside = &rest[..end];
            rest = rest.get(end + 1..).unwrap_or("");
            if !plain.is_empty() {
                pieces.push(Piece::Text(std::mem::take(&mut plain).into()));
            }
            let (value, look) = split_look(inside);
            pieces.push(if value.trim().is_empty() {
                Piece::Argument(None, look.into())
            } else if let Ok(number) = value.trim().parse() {
                Piece::Argument(Some(number), look.into())
            } else {
                let mut inner = Parser::new(self.file, tokens(value));
                for token in &mut inner.tokens {
                    token.line = place.line;
                }
                Piece::Value(Box::new(inner.expr()?), look.into())
            });
        }
        plain.push_str(rest);
        if !plain.is_empty() {
            pieces.push(Piece::Text(plain.into()));
        }
        Ok(pieces)
    }

    /// A string of the interface, where `{…}` stands for a value.
    fn shown_text(&mut self) -> Read<Expr> {
        let place = self.place();
        let Tok::Text(text) = self.step() else {
            return self.fail("expected a text");
        };
        let pieces = self.pieces(&text, place)?;
        Ok(Expr {
            kind: Kind::Format(pieces, Vec::new()),
            place,
        })
    }
}

fn word_expr(name: &Name, place: Place) -> Expr {
    Expr {
        kind: Kind::Path(Path {
            words: vec![name.clone()],
            types: Vec::new(),
        }),
        place,
    }
}

/// Where the `}` stands that belongs to the brace before `text`.
fn closing(text: &str) -> usize {
    let mut deep = 0;
    let mut quoted = false;
    for (at, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '{' if !quoted => deep += 1,
            '}' if !quoted && deep == 0 => return at,
            '}' if !quoted => deep -= 1,
            _ => {}
        }
    }
    text.len()
}

/// `value:.1` in the value and how to write it. `a::b` has no such part.
fn split_look(text: &str) -> (&str, &str) {
    let bytes = text.as_bytes();
    let mut deep = 0;
    for (at, c) in text.char_indices() {
        match c {
            '(' | '[' | '{' => deep += 1,
            ')' | ']' | '}' => deep -= 1,
            ':' if deep == 0 => {
                let double = bytes.get(at + 1) == Some(&b':') || (at > 0 && bytes[at - 1] == b':');
                if !double {
                    return (&text[..at], &text[at + 1..]);
                }
            }
            _ => {}
        }
    }
    (text, "")
}
