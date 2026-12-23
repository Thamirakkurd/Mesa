//! Expressions and the steps of a function.

use std::rc::Rc;

use super::ast::{
    Arg, Arm, Call, Expr, For, Function, Kind, Name, Names, Param, Piece, Sort, Step, Test, Try,
    Type, When,
};
use super::lex::{self, Part, Tok};
use super::{Read, Reader};

/// Signs between two values, from those that bind the least to those that bind the most. The
/// second part says whether they may stand at the start of a line.
const LEVELS: [(&[&str], bool); 9] = [
    (&["||"], true),
    (&["&&"], true),
    (&["==", "!=", "===", "!=="], false),
    (&["<", ">", "<=", ">="], false),
    // `in` and `is`
    (&[], false),
    (&["?:"], true),
    // `a to b`
    (&[], false),
    (&["..", "..<"], false),
    (&["+", "-"], false),
];
const LEVEL_IN: usize = 4;
const LEVEL_WORDS: usize = 6;

/// Words that are no names of functions between two values.
const NO_INFIX: [&str; 7] = ["else", "in", "is", "as", "by", "where", "while"];

fn unit(line: u32) -> Expr {
    Expr {
        kind: Kind::Block([].into()),
        line,
    }
}

impl Reader {
    /// Steps up to the closing bracket.
    pub(super) fn steps(&mut self) -> Read<Rc<[Step]>> {
        let mut steps = Vec::new();
        while !self.take_sign("}") {
            if self.take_sign(";") {
                continue;
            }
            if self.is_end() {
                return self.wrong("expected `}`");
            }
            steps.push(self.one_step()?);
            if !(self.is_sign("}") || self.is_sign(";") || self.token(0).first) {
                return self.wrong("expected a new line");
            }
        }
        Ok(steps.into())
    }

    fn one_step(&mut self) -> Read<Step> {
        if self.is_declaration() {
            return self.local();
        }
        Ok(Step::Value(self.statement()?))
    }

    /// An expression, or one that gives something a new value.
    fn statement(&mut self) -> Read<Expr> {
        self.notes()?;
        let line = self.line();
        let target = self.expr()?;
        for sign in ["=", "+=", "-=", "*=", "/=", "%="] {
            if self.is_sign(sign) && !self.new_line() {
                self.step();
                let value = self.expr()?;
                let kind = Kind::Assign(sign, Box::new(target), Box::new(value));
                return Ok(Expr { kind, line });
            }
        }
        Ok(target)
    }

    pub(super) fn expr(&mut self) -> Read<Expr> {
        self.level(0)
    }

    /// `Repo by other {`: the bracket begins the body of the class.
    pub(super) fn expr_before_body(&mut self) -> Read<Expr> {
        let line = self.line();
        let mut value = Expr {
            kind: Kind::Name(self.name()?),
            line,
        };
        loop {
            if self.take_sign(".") {
                let name = self.name()?;
                value = Expr {
                    kind: Kind::Member(Box::new(value), name, false),
                    line,
                };
            } else if self.is_sign("(") {
                let args = self.args()?;
                let call = Call {
                    on: value,
                    types: Vec::new(),
                    args,
                    trailing: false,
                };
                value = Expr {
                    kind: Kind::Call(Box::new(call)),
                    line,
                };
            } else {
                return Ok(value);
            }
        }
    }

    fn level(&mut self, level: usize) -> Read<Expr> {
        let Some((signs, may_begin)) = LEVELS.get(level) else {
            return self.times();
        };
        let mut left = self.level(level + 1)?;
        loop {
            let line = self.line();
            if self.new_line() && !may_begin {
                return Ok(left);
            }
            if level == LEVEL_IN {
                let not = self.is_sign("!")
                    && self.token(1).glued
                    && self.word_at(1).is_some_and(|w| matches!(&**w, "in" | "is"));
                let word = self.word_at(usize::from(not)).cloned();
                let Some("in" | "is") = word.as_deref() else {
                    return Ok(left);
                };
                self.step();
                if not {
                    self.step();
                }
                let left_box = Box::new(left);
                let kind = if word.as_deref() == Some("is") {
                    Kind::Is(left_box, self.ty()?, !not)
                } else {
                    Kind::In(left_box, Box::new(self.level(level + 1)?), !not)
                };
                left = Expr { kind, line };
                continue;
            }
            if level == LEVEL_WORDS {
                let Some(name) = self.word_at(0).cloned() else {
                    return Ok(left);
                };
                if NO_INFIX.contains(&&*name) {
                    return Ok(left);
                }
                self.step();
                let right = self.level(level + 1)?;
                left = Expr {
                    kind: Kind::Infix(Box::new(left), name, Box::new(right)),
                    line,
                };
                continue;
            }
            let Some(sign) = signs.iter().find(|sign| self.is_sign(sign)) else {
                return Ok(left);
            };
            self.step();
            let right = self.level(level + 1)?;
            left = Expr {
                kind: Kind::Binary(sign, Box::new(left), Box::new(right)),
                line,
            };
        }
    }

    fn times(&mut self) -> Read<Expr> {
        let mut left = self.casts()?;
        while !self.new_line() {
            let line = self.line();
            let Some(sign) = ["*", "/", "%"].into_iter().find(|sign| self.is_sign(sign)) else {
                break;
            };
            self.step();
            let right = self.casts()?;
            left = Expr {
                kind: Kind::Binary(sign, Box::new(left), Box::new(right)),
                line,
            };
        }
        Ok(left)
    }

    fn casts(&mut self) -> Read<Expr> {
        let mut value = self.before_value()?;
        while self.is_word("as") {
            let line = self.line();
            self.step();
            let safe = self.take_sign("?");
            let ty = self.ty()?;
            value = Expr {
                kind: Kind::As(Box::new(value), ty, safe),
                line,
            };
        }
        Ok(value)
    }

    /// `-x`, `!x`, `++x`
    fn before_value(&mut self) -> Read<Expr> {
        let line = self.line();
        for (sign, by) in [("++", 1), ("--", -1)] {
            if self.take_sign(sign) {
                let value = Box::new(self.before_value()?);
                let kind = Kind::Step(value, by, true);
                return Ok(Expr { kind, line });
            }
        }
        // `!!x` is one sign here.
        if self.take_sign("!!") {
            let value = Box::new(self.before_value()?);
            let once = Expr {
                kind: Kind::Unary("!", value),
                line,
            };
            let kind = Kind::Unary("!", Box::new(once));
            return Ok(Expr { kind, line });
        }
        for sign in ["-", "!", "+"] {
            if self.take_sign(sign) {
                let value = Box::new(self.before_value()?);
                let kind = Kind::Unary(sign, value);
                return Ok(Expr { kind, line });
            }
        }
        self.after_value()
    }

    /// A value with everything that follows it: `.name`, `(…)`, `[…]`, `!!`, `++`.
    fn after_value(&mut self) -> Read<Expr> {
        let mut value = self.value()?;
        loop {
            let line = self.line();
            let kind = if self.is_sign(".") || self.is_sign("?.") {
                let safe = self.is_sign("?.");
                self.step();
                let name = self.name()?;
                Kind::Member(Box::new(value), name, safe)
            } else if self.is_sign("::") {
                self.step();
                Kind::Reference(Some(Box::new(value)), self.name()?)
            } else if self.new_line() {
                return Ok(value);
            } else if self.is_sign("(") {
                let args = self.args()?;
                self.call(value, Vec::new(), args)?
            } else if self.is_sign("{") && can_be_called(&value) {
                self.call(value, Vec::new(), Vec::new())?
            } else if self.starts_lambda_with_label() && can_be_called(&value) {
                self.call(value, Vec::new(), Vec::new())?
            } else if self.is_sign("<") && can_be_called(&value) {
                let types = self.guess(|reader| {
                    let types = reader.type_args()?;
                    let next = ["(", "{", ".", "?.", "::"];
                    if next.iter().any(|sign| reader.is_sign(sign)) && !reader.new_line() {
                        return Ok(types);
                    }
                    reader.wrong("no types")
                });
                let Some(types) = types else {
                    return Ok(value);
                };
                if self.is_sign("(") {
                    let args = self.args()?;
                    self.call(value, types, args)?
                } else if self.is_sign("{") {
                    self.call(value, types, Vec::new())?
                } else {
                    continue;
                }
            } else if self.take_sign("[") {
                Kind::Index(Box::new(value), self.list("]", Self::expr)?)
            } else if self.take_sign("!!") {
                Kind::Sure(Box::new(value))
            } else if self.take_sign("++") {
                Kind::Step(Box::new(value), 1, false)
            } else if self.take_sign("--") {
                Kind::Step(Box::new(value), -1, false)
            } else {
                return Ok(value);
            };
            value = Expr { kind, line };
        }
    }

    /// `forEach item@{ … }`
    fn starts_lambda_with_label(&self) -> bool {
        self.word_at(0).is_some()
            && self.is_sign_at(1, "@")
            && self.token(1).glued
            && self.is_sign_at(2, "{")
    }

    /// A call, with the function that may follow it.
    fn call(&mut self, on: Expr, types: Vec<Type>, mut args: Vec<Arg>) -> Read<Kind> {
        let mut trailing = false;
        let mut name = match &on.kind {
            Kind::Name(name) | Kind::Member(_, name, _) => name.clone(),
            _ => "".into(),
        };
        if !self.new_line() {
            if self.starts_lambda_with_label() {
                name = self.name()?;
                self.step();
            }
            // `remember @Composable { … }` hardly ever happens.
            if self.is_sign("{") {
                trailing = true;
                let line = self.line();
                let value = Expr {
                    kind: Kind::Lambda(Rc::new(self.lambda(name)?)),
                    line,
                };
                args.push(Arg {
                    name: None,
                    value,
                    spread: false,
                });
            }
        }
        Ok(Kind::Call(Box::new(Call {
            on,
            types,
            args,
            trailing,
        })))
    }

    pub(super) fn args(&mut self) -> Read<Vec<Arg>> {
        self.sign("(")?;
        self.list(")", |reader| {
            reader.notes()?;
            let mut name = None;
            if reader.is_sign_at(1, "=") {
                name = reader.word_at(0).cloned();
            }
            if name.is_some() {
                reader.step();
                reader.step();
            }
            let spread = reader.take_sign("*");
            let value = reader.expr()?;
            Ok(Arg {
                name,
                value,
                spread,
            })
        })
    }

    /// `{ a, b -> … }`. `name` is that of the function it is given to: `return@name`.
    fn lambda(&mut self, name: Name) -> Read<Function> {
        let line = self.line();
        self.sign("{")?;
        self.within(false, |reader| {
            let params = reader.guess(|reader| {
                let mut params = Vec::new();
                while !reader.take_sign("->") {
                    let names = if reader.is_sign("(") {
                        Names::Parts(reader.parts()?)
                    } else {
                        Names::One(reader.name()?)
                    };
                    let ty = if reader.take_sign(":") {
                        reader.ty()?
                    } else {
                        Type::default()
                    };
                    params.push(Param {
                        names,
                        ty,
                        default: None,
                        many: false,
                        is_property: false,
                    });
                    if !reader.take_sign(",") && !reader.is_sign("->") {
                        return reader.wrong("no parameters");
                    }
                }
                Ok(params)
            });
            let params = params.unwrap_or_else(|| {
                vec![Param {
                    names: Names::One("it".into()),
                    ty: Type::default(),
                    default: None,
                    many: false,
                    is_property: false,
                }]
            });
            let body = reader.steps()?;
            Ok(Function {
                name,
                params,
                body: Some(body),
                gives_last: true,
                is_lambda: true,
                file: reader.file,
                line,
                end: reader.line_before(),
                ..Function::default()
            })
        })
    }

    /// What is done after a condition: a block or one step.
    fn branch(&mut self) -> Read<Expr> {
        let line = self.line();
        if self.is_sign("{") {
            return Ok(Expr {
                kind: Kind::Block(self.block()?),
                line,
            });
        }
        if self.is_sign(";") {
            return Ok(unit(line));
        }
        self.within(false, Self::statement)
    }

    fn condition(&mut self) -> Read<Expr> {
        self.sign("(")?;
        self.within(true, |reader| {
            let value = reader.expr()?;
            reader.sign(")")?;
            Ok(value)
        })
    }

    fn value(&mut self) -> Read<Expr> {
        let line = self.line();
        let kind = match self.tok().clone() {
            Tok::Int(n) => {
                self.step();
                Kind::Int(n)
            }
            Tok::Float(n) => {
                self.step();
                Kind::Float(n)
            }
            Tok::Char(c) => {
                self.step();
                Kind::Char(c)
            }
            Tok::Text(parts) => {
                self.step();
                self.text(parts)
            }
            Tok::Sign("(") => {
                self.step();
                return self.within(true, |reader| {
                    let value = reader.expr()?;
                    reader.sign(")")?;
                    Ok(value)
                });
            }
            Tok::Sign("{") => Kind::Lambda(Rc::new(self.lambda("".into())?)),
            Tok::Sign("@") => {
                self.notes()?;
                return self.value();
            }
            Tok::Sign("::") => {
                self.step();
                Kind::Reference(None, self.name()?)
            }
            Tok::Word(word) => {
                self.step();
                return self.word(&word, line);
            }
            _ => return self.wrong("expected a value"),
        };
        Ok(Expr { kind, line })
    }

    /// The label right behind a word, as in `return@launch`.
    fn label(&mut self) -> Option<Name> {
        if !(self.is_sign("@") && self.token(0).glued) {
            return None;
        }
        let label = self.word_at(1).cloned()?;
        self.step();
        self.step();
        Some(label)
    }

    fn word(&mut self, word: &Name, line: u32) -> Read<Expr> {
        let kind = match &**word {
            "null" => Kind::Null,
            "true" => Kind::Bool(true),
            "false" => Kind::Bool(false),
            "this" => Kind::This(self.label()),
            "super" => {
                self.label();
                if self.is_sign("<") {
                    self.type_args()?;
                }
                Kind::Super
            }
            "if" => {
                let head = Box::new(self.condition()?);
                let then = Box::new(self.branch()?);
                let at = self.at;
                self.take_sign(";");
                let other = if self.take_word("else") {
                    Some(Box::new(self.branch()?))
                } else {
                    self.at = at;
                    None
                };
                Kind::If(head, then, other)
            }
            "when" if self.is_sign("(") || self.is_sign("{") => self.when()?,
            "try" if self.is_sign("{") => self.trying()?,
            "for" if self.is_sign("(") => self.for_loop(None)?,
            "while" if self.is_sign("(") => self.while_loop(None)?,
            "do" if self.is_sign("{") => self.do_loop(None)?,
            "return" => {
                let label = self.label();
                let ends = self.token(0).first
                    || matches!(self.tok(), Tok::Sign("}" | ")" | ";" | "," | "]") | Tok::End)
                    || self.is_word("else");
                let value = if ends {
                    None
                } else {
                    Some(Box::new(self.expr()?))
                };
                Kind::Return(value, label)
            }
            "break" => Kind::Break(self.label()),
            "continue" => Kind::Continue(self.label()),
            "throw" => Kind::Throw(Box::new(self.expr()?)),
            "object" if self.is_sign(":") || self.is_sign("{") => {
                let class = self.class("".into(), Sort::Object, line)?;
                Kind::Object(Rc::new(class))
            }
            "fun" if self.is_sign("(") => {
                let mut function = self.function(line)?;
                function.is_lambda = true;
                Kind::Lambda(Rc::new(function))
            }
            "suspend" if self.is_sign("{") => Kind::Lambda(Rc::new(self.lambda(word.clone())?)),
            _ if self.is_sign("@") && self.token(0).glued && !self.token(1).glued => {
                // `outer@ for (…)`
                self.step();
                return self.labeled(word.clone());
            }
            _ if self.is_sign("@") && self.token(0).glued && self.is_sign_at(1, "{") => {
                self.step();
                Kind::Lambda(Rc::new(self.lambda(word.clone())?))
            }
            _ => Kind::Name(word.clone()),
        };
        Ok(Expr { kind, line })
    }

    fn labeled(&mut self, label: Name) -> Read<Expr> {
        let line = self.line();
        let label = Some(label);
        let kind = if self.take_word("for") {
            self.for_loop(label)?
        } else if self.take_word("while") {
            self.while_loop(label)?
        } else if self.take_word("do") {
            self.do_loop(label)?
        } else if self.is_sign("{") {
            Kind::Lambda(Rc::new(self.lambda(label.unwrap_or_default())?))
        } else {
            return self.expr();
        };
        Ok(Expr { kind, line })
    }

    fn for_loop(&mut self, label: Option<Name>) -> Read<Kind> {
        self.sign("(")?;
        let (names, from) = self.within(true, |reader| {
            reader.notes()?;
            let names = if reader.is_sign("(") {
                Names::Parts(reader.parts()?)
            } else {
                Names::One(reader.name()?)
            };
            if reader.take_sign(":") {
                reader.ty()?;
            }
            if !reader.take_word("in") {
                return reader.wrong("expected `in`");
            }
            let from = reader.expr()?;
            reader.sign(")")?;
            Ok((names, from))
        })?;
        let body = self.branch()?;
        Ok(Kind::For(Box::new(For {
            label,
            names,
            from,
            body,
        })))
    }

    fn while_loop(&mut self, label: Option<Name>) -> Read<Kind> {
        let head = Box::new(self.condition()?);
        let body = Box::new(self.branch()?);
        Ok(Kind::While(label, head, body, false))
    }

    fn do_loop(&mut self, label: Option<Name>) -> Read<Kind> {
        let body = Box::new(self.branch()?);
        if !self.take_word("while") {
            return self.wrong("expected `while`");
        }
        let head = Box::new(self.condition()?);
        Ok(Kind::While(label, head, body, true))
    }

    fn when(&mut self) -> Read<Kind> {
        let (mut name, mut subject) = (None, None);
        if self.take_sign("(") {
            subject = self.within(true, |reader| {
                reader.notes()?;
                if reader.take_word("val") {
                    name = Some(reader.name()?);
                    if reader.take_sign(":") {
                        reader.ty()?;
                    }
                    reader.sign("=")?;
                }
                let subject = reader.expr()?;
                reader.sign(")")?;
                Ok(Some(subject))
            })?;
        }
        self.sign("{")?;
        let arms = self.within(false, |reader| {
            let mut arms = Vec::new();
            while !reader.take_sign("}") {
                if reader.take_sign(";") {
                    continue;
                }
                arms.push(reader.arm()?);
            }
            Ok(arms)
        })?;
        Ok(Kind::When(Box::new(When {
            name,
            subject,
            arms,
        })))
    }

    fn arm(&mut self) -> Read<Arm> {
        let mut tests = Vec::new();
        if self.is_word("else") && self.is_sign_at(1, "->") {
            self.step();
        } else {
            while !self.is_sign("->") {
                let not = self.is_sign("!")
                    && self.word_at(1).is_some_and(|w| matches!(&**w, "in" | "is"));
                if not {
                    self.step();
                }
                tests.push(if self.take_word("is") {
                    Test::Is(self.ty()?, !not)
                } else if self.take_word("in") {
                    Test::In(self.expr()?, !not)
                } else {
                    Test::Value(self.expr()?)
                });
                if !self.take_sign(",") {
                    break;
                }
            }
        }
        self.sign("->")?;
        let body = self.branch()?;
        Ok(Arm { tests, body })
    }

    fn trying(&mut self) -> Read<Kind> {
        let body = self.branch()?;
        let mut catches = Vec::new();
        while self.is_word("catch") && self.is_sign_at(1, "(") {
            self.step();
            self.step();
            let (name, ty) = self.within(true, |reader| {
                reader.notes()?;
                let name = reader.name()?;
                reader.sign(":")?;
                let ty = reader.ty()?;
                reader.take_sign(",");
                reader.sign(")")?;
                Ok((name, ty))
            })?;
            catches.push((name, ty, self.branch()?));
        }
        let finally = if self.is_word("finally") && self.is_sign_at(1, "{") {
            self.step();
            Some(self.branch()?)
        } else {
            None
        };
        Ok(Kind::Try(Box::new(Try {
            body,
            catches,
            finally,
        })))
    }

    /// A string. The code in it is read like any other.
    fn text(&mut self, parts: Vec<Part>) -> Kind {
        let mut pieces = Vec::with_capacity(parts.len());
        for part in parts {
            pieces.push(match part {
                Part::Words(words) => Piece::Words(words.into()),
                Part::Code(code, line) => {
                    let mut inner = Reader::new(self.file, lex::tokens(&code, line));
                    inner.guessing = self.guessing;
                    let value = inner.expr();
                    self.unclear.append(&mut inner.unclear);
                    match value {
                        Ok(value) => Piece::Value(value),
                        Err(_) => Piece::Words("".into()),
                    }
                }
            });
        }
        match pieces.as_slice() {
            [] => Kind::Text("".into()),
            [Piece::Words(words)] => Kind::Text(words.clone()),
            _ => Kind::Template(pieces),
        }
    }
}

/// `name { … }` is a call, `3 { … }` and `if (x) … { … }` are not.
fn can_be_called(value: &Expr) -> bool {
    matches!(
        value.kind,
        Kind::Name(_) | Kind::Member(..) | Kind::Call(_) | Kind::This(_) | Kind::Index(..)
    )
}
