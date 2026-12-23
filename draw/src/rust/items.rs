//! Functions, structures and everything else that stands in a file.

use std::rc::Rc;

use super::{Parser, Read, Tok, Token, Unclear};
use crate::ast::{Choice, Function, Item, Name, Path, Structure, Type, Variant};

/// The attributes before an item, as far as they matter.
#[derive(Default)]
struct Marks {
    is_part: bool,
    is_test: bool,
    is_default: bool,
    /// The names in `#[wasm_bindgen(js_namespace = …, js_name = …)]`.
    script: Option<(Vec<Name>, Option<Name>)>,
}

impl Parser {
    pub(super) fn items(&mut self) -> Vec<Item> {
        let mut all = Vec::new();
        while *self.tok() != Tok::End && !self.is("}") {
            let from = self.at;
            match self.item() {
                Ok(items) => all.extend(items),
                Err(unclear) => {
                    self.unclear.push(unclear);
                    self.at = from;
                    self.skip_item();
                }
            }
        }
        all
    }

    /// Step over an item: up to its `;`, or its last brace.
    fn skip_item(&mut self) {
        loop {
            match self.tok() {
                Tok::Sign("{") => return self.skip_group(),
                Tok::Sign("(" | "[") => self.skip_group(),
                Tok::Sign(";") => {
                    self.at += 1;
                    return;
                }
                Tok::Sign("}") | Tok::End => return,
                _ => self.at += 1,
            }
        }
    }

    pub(super) fn attributes_skipped(&mut self) {
        self.marks();
    }

    fn marks(&mut self) -> Marks {
        let mut marks = Marks::default();
        while self.is("#") {
            self.at += 1;
            self.eat("!");
            let from = self.at;
            self.skip_group();
            let words: Vec<&str> = self.tokens[from..self.at]
                .iter()
                .filter_map(|token| match &token.tok {
                    Tok::Word(word) => Some(&**word),
                    _ => None,
                })
                .collect();
            match words.first() {
                Some(&"component") => marks.is_part = true,
                Some(&"test") => marks.is_test = true,
                Some(&"cfg") if words.contains(&"test") && !words.contains(&"not") => {
                    marks.is_test = true;
                }
                Some(&"default") => marks.is_default = true,
                Some(&"wasm_bindgen") => {
                    marks.script = Some(script_names(&self.tokens[from..self.at]));
                }
                _ => {}
            }
        }
        marks
    }

    fn visibility(&mut self) {
        if self.eat_word("pub") && self.is("(") {
            self.skip_group();
        }
    }

    /// Whether an item starts here, inside a function.
    pub(super) fn starts_item(&self) -> bool {
        let Tok::Word(word) = self.tok() else {
            return false;
        };
        match &**word {
            "fn" | "struct" | "enum" | "impl" | "use" | "static" | "trait" | "mod" => true,
            "const" => matches!(self.ahead(1), Tok::Word(_)),
            _ => false,
        }
    }

    pub(super) fn item(&mut self) -> Read<Vec<Item>> {
        let marks = self.marks();
        if marks.is_test {
            self.skip_item();
            return Ok(Vec::new());
        }
        self.visibility();
        while (self.is_word("const")
            && matches!(self.ahead(1), Tok::Word(w) if matches!(&**w, "fn" | "unsafe" | "async")))
            || self.is_word("async")
            || (self.is_word("unsafe") && !matches!(self.ahead(1), Tok::Sign("{")))
            || self.is_word("default")
        {
            self.at += 1;
        }
        let Tok::Word(word) = self.tok().clone() else {
            return self.fail("expected an item");
        };
        match &*word {
            "extern" => {
                self.at += 1;
                if matches!(self.tok(), Tok::Text(_)) {
                    self.at += 1;
                }
                if self.eat("{") {
                    let all = self.items();
                    self.want("}")?;
                    return Ok(all);
                }
                if self.is_word("fn") {
                    return self.item();
                }
                self.skip_item();
                Ok(Vec::new())
            }
            "fn" => Ok(vec![Item::Function(Rc::new(self.function(&marks)?))]),
            "struct" | "union" => self.structure(),
            "enum" => self.choice(),
            "impl" => self.methods(),
            "const" | "static" => {
                self.at += 1;
                self.eat_word("mut");
                let name = self.word()?;
                let ty = if self.eat(":") {
                    self.ty()?
                } else {
                    Type::default()
                };
                if !self.eat("=") {
                    self.want(";")?;
                    return Ok(Vec::new());
                }
                let value = self.expr()?;
                self.want(";")?;
                Ok(vec![Item::Constant(name, ty, Rc::new(value))])
            }
            "type" => {
                self.at += 1;
                let name = self.word()?;
                if self.is("<") {
                    self.skip_angles();
                }
                if !self.eat("=") {
                    self.skip_item();
                    return Ok(Vec::new());
                }
                let ty = self.ty()?;
                self.want(";")?;
                Ok(vec![Item::Alias(name, ty)])
            }
            "use" => {
                self.at += 1;
                self.eat("::");
                let mut all = Vec::new();
                self.imports(&mut Vec::new(), &mut all)?;
                self.want(";")?;
                Ok(all)
            }
            "mod" => {
                self.at += 1;
                let name = self.word()?;
                if self.eat(";") {
                    return Ok(Vec::new());
                }
                self.want("{")?;
                let all = self.items();
                self.want("}")?;
                Ok(vec![Item::Module(name, all)])
            }
            _ => {
                self.skip_item();
                Ok(Vec::new())
            }
        }
    }

    fn imports(&mut self, before: &mut Vec<Name>, all: &mut Vec<Item>) -> Read<()> {
        let depth = before.len();
        loop {
            if self.eat("{") {
                while !self.eat("}") {
                    self.imports(before, all)?;
                    self.eat(",");
                }
                break;
            }
            if self.eat("*") {
                break;
            }
            let word = self.word()?;
            before.push(word);
            if self.eat("::") {
                continue;
            }
            let mut name = before[before.len() - 1].clone();
            if &*name == "self" {
                before.pop();
                name = before.last().cloned().unwrap_or_default();
            }
            if self.eat_word("as") {
                name = self.word()?;
            }
            all.push(Item::Use(
                name,
                Path {
                    words: before.clone(),
                    types: Vec::new(),
                },
            ));
            break;
        }
        before.truncate(depth);
        Ok(())
    }

    fn function(&mut self, marks: &Marks) -> Read<Function> {
        let place = self.place();
        self.at += 1;
        let name = self.word()?;
        if self.is("<") {
            self.skip_angles();
        }
        self.want("(")?;
        let mut params = Vec::new();
        while !self.eat(")") {
            self.attributes_skipped();
            while matches!(self.tok(), Tok::Sign("&") | Tok::Life(_)) {
                self.at += 1;
            }
            let pattern = self.pattern()?;
            let ty = if self.eat(":") {
                self.ty()?
            } else {
                Type::default()
            };
            params.push((pattern, ty));
            if !self.eat(",") {
                self.want(")")?;
                break;
            }
        }
        let script = marks.script.as_ref().map(|(space, renamed)| {
            let mut words = space.clone();
            words.push(renamed.as_ref().unwrap_or(&name).clone());
            Name::from(words.join("."))
        });
        let result = if self.eat("->") {
            self.ty()?
        } else {
            Type::default()
        };
        if self.is_word("where") {
            while !self.is("{") && !self.is(";") {
                self.at += 1;
            }
        }
        let body = if self.eat(";") {
            None
        } else {
            let from = self.at;
            match self.block() {
                Ok(body) => Some(body),
                Err(unclear) => {
                    // The function is known, only not what it does.
                    self.unclear.push(Unclear {
                        why: format!("{name}: {}", unclear.why),
                        ..unclear
                    });
                    self.no_struct = false;
                    self.at = from;
                    self.skip_group();
                    None
                }
            }
        };
        Ok(Function {
            name,
            params,
            result,
            body,
            script,
            is_part: marks.is_part,
            place,
            end: self.last_line(),
        })
    }

    fn field(&mut self) -> Read<(Name, Type)> {
        self.attributes_skipped();
        self.visibility();
        let name = self.word()?;
        self.want(":")?;
        Ok((name, self.ty()?))
    }

    fn tuple_field(&mut self) -> Read<Type> {
        self.attributes_skipped();
        self.visibility();
        self.ty()
    }

    fn structure(&mut self) -> Read<Vec<Item>> {
        self.at += 1;
        let name = self.word()?;
        if self.is("<") {
            self.skip_angles();
        }
        while self.is_word("where") || !matches!(self.tok(), Tok::Sign("{" | "(" | ";") | Tok::End)
        {
            self.at += 1;
        }
        let fields = if self.eat("{") {
            self.comma_list("}", Self::field)?
        } else if self.eat("(") {
            let types = self.comma_list(")", Self::tuple_field)?;
            self.eat(";");
            numbered(types)
        } else {
            self.eat(";");
            Vec::new()
        };
        Ok(vec![Item::Structure(Rc::new(Structure { name, fields }))])
    }

    fn variant(&mut self) -> Read<Variant> {
        let marks = self.marks();
        let name = self.word()?;
        let mut named = false;
        let fields = if self.eat("(") {
            numbered(self.comma_list(")", Self::tuple_field)?)
        } else if self.eat("{") {
            named = true;
            self.comma_list("}", Self::field)?
        } else {
            Vec::new()
        };
        if self.eat("=") {
            self.expr()?;
        }
        Ok(Variant {
            name,
            fields,
            named,
            is_default: marks.is_default,
        })
    }

    fn choice(&mut self) -> Read<Vec<Item>> {
        self.at += 1;
        let name = self.word()?;
        if self.is("<") {
            self.skip_angles();
        }
        self.want("{")?;
        let variants = self.comma_list("}", Self::variant)?;
        Ok(vec![Item::Choice(Rc::new(Choice { name, variants }))])
    }

    fn methods(&mut self) -> Read<Vec<Item>> {
        self.at += 1;
        if self.is("<") {
            self.skip_angles();
        }
        self.eat("!");
        let first = self.ty()?;
        let (name, of) = if self.eat_word("for") {
            let name = self.ty()?.name;
            let of = Path {
                words: vec![first.name],
                types: first.args,
            };
            (name, Some(of))
        } else {
            (first.name, None)
        };
        while !self.is("{") && *self.tok() != Tok::End {
            self.at += 1;
        }
        self.want("{")?;
        let all = self.items();
        self.want("}")?;
        Ok(vec![Item::Methods(name, of, all)])
    }
}

fn numbered(types: Vec<Type>) -> Vec<(Name, Type)> {
    let name = |at: usize| at.to_string().into();
    let all = types.into_iter().enumerate();
    all.map(|(at, ty)| (name(at), ty)).collect()
}

/// The namespace and the name of a function in the scripts of the app.
fn script_names(tokens: &[Token]) -> (Vec<Name>, Option<Name>) {
    let after = |key: &str| {
        let is_key = |token: &Token| matches!(&token.tok, Tok::Word(word) if &**word == key);
        let at = tokens.iter().position(is_key)?;
        let rest = tokens[at + 2..].iter();
        let ends = |token: &&Token| !matches!(token.tok, Tok::Sign("]" | ")"));
        let is_list = matches!(tokens.get(at + 2)?.tok, Tok::Sign("["));
        let names = rest.take_while(ends).filter_map(|token| match &token.tok {
            Tok::Word(name) | Tok::Text(name) => Some(name.clone()),
            _ => None,
        });
        Some(
            names
                .take(if is_list { 9 } else { 1 })
                .collect::<Vec<Name>>(),
        )
    };
    let name = after("js_name").and_then(|names| names.into_iter().next());
    (after("js_namespace").unwrap_or_default(), name)
}
