//! Files, classes, functions and properties.

use std::rc::Rc;

use super::ast::{
    Above, Class, Entry, File, Function, Maker, Member, Name, Names, Param, Sort, Step, Type,
    Variable,
};
use super::lex::Tok;
use super::{Read, Reader};

const MODIFIERS: [&str; 30] = [
    "public",
    "private",
    "internal",
    "protected",
    "open",
    "override",
    "abstract",
    "final",
    "sealed",
    "data",
    "inline",
    "value",
    "suspend",
    "operator",
    "infix",
    "tailrec",
    "external",
    "const",
    "lateinit",
    "vararg",
    "noinline",
    "crossinline",
    "companion",
    "inner",
    "enum",
    "annotation",
    "expect",
    "actual",
    "reified",
    "fun",
];

/// Words that begin a declaration.
const BEGINS: [&str; 9] = [
    "val",
    "var",
    "fun",
    "class",
    "interface",
    "object",
    "typealias",
    "constructor",
    "init",
];

/// What stands before a declaration.
#[derive(Default)]
struct Before {
    words: Vec<Name>,
    is_composable: bool,
}

impl Before {
    fn has(&self, word: &str) -> bool {
        self.words.iter().any(|found| **found == *word)
    }
}

impl Reader {
    pub(super) fn file(&mut self) -> File {
        let mut file = File::default();
        while !self.is_end() {
            let from = self.at;
            if self.top(&mut file).is_err() || self.at == from {
                self.recover();
            }
        }
        file
    }

    /// After a mistake: go on with the next declaration at the start of a line.
    fn recover(&mut self) {
        self.loose = false;
        self.step();
        while !self.is_end() {
            if self.token(0).first && self.is_declaration() {
                return;
            }
            if matches!(self.tok(), Tok::Sign("{")) {
                self.skip_brackets();
            } else {
                self.step();
            }
        }
    }

    fn path(&mut self) -> Read<Name> {
        let mut path = self.name()?.to_string();
        while self.is_sign(".") {
            self.step();
            path.push('.');
            if self.take_sign("*") {
                path.push('*');
            } else {
                path.push_str(&self.name()?);
            }
        }
        Ok(path.into())
    }

    fn top(&mut self, file: &mut File) -> Read<()> {
        if self.take_sign(";") {
            return Ok(());
        }
        if self.is_sign("@") && self.word_at(1).is_some_and(|word| &**word == "file") {
            self.notes()?;
            return Ok(());
        }
        if self.take_word("package") {
            file.package = self.path()?;
            return Ok(());
        }
        if self.take_word("import") {
            let path = self.path()?;
            let name = if self.take_word("as") {
                self.name()?
            } else {
                path.rsplit('.').next().unwrap_or("").into()
            };
            file.imports.push((name, path));
            return Ok(());
        }
        let before = self.before()?;
        if self.take_word("typealias") {
            let name = self.name()?;
            if self.is_sign("<") {
                self.type_args()?;
            }
            self.sign("=")?;
            file.aliases.push((name, self.ty()?));
            return Ok(());
        }
        match self.declaration(before)? {
            Step::Function(function) => file.functions.push(function),
            Step::Variable(variable) => file.variables.push(variable),
            Step::Class(class) => file.classes.push(class),
            Step::Value(_) | Step::Parts(..) => {}
        }
        Ok(())
    }

    /// Whether a declaration begins here and not something like `data.load()`.
    pub(super) fn is_declaration(&self) -> bool {
        let mut ahead = 0;
        loop {
            let token = self.token(ahead);
            let after = self.word_at(ahead + 1).is_some();
            match &token.tok {
                Tok::Sign("@") => {
                    ahead += 2;
                    while self.is_sign_at(ahead, ".") || self.is_sign_at(ahead, ":") {
                        ahead += 2;
                    }
                    if self.is_sign_at(ahead, "(") {
                        let mut deep = 0;
                        loop {
                            match &self.token(ahead).tok {
                                Tok::Sign("(") => deep += 1,
                                Tok::Sign(")") => deep -= 1,
                                Tok::End => return false,
                                _ => {}
                            }
                            ahead += 1;
                            if deep == 0 {
                                break;
                            }
                        }
                    }
                }
                Tok::Word(word) => match &**word {
                    "val" | "var" | "class" | "typealias" => return true,
                    "interface" => return after,
                    "fun" => {
                        // `fun (x: Int) = …` is a value.
                        return !self.is_sign_at(ahead + 1, "(");
                    }
                    "object" => return after,
                    "constructor" => return self.is_sign_at(ahead + 1, "("),
                    "init" => return self.is_sign_at(ahead + 1, "{"),
                    word if MODIFIERS.contains(&word)
                        && (after || self.is_sign_at(ahead + 1, "@")) =>
                    {
                        ahead += 1;
                    }
                    _ => return false,
                },
                _ => return false,
            }
        }
    }

    /// Notes and modifiers.
    fn before(&mut self) -> Read<Before> {
        let mut before = Before::default();
        loop {
            let notes = self.notes()?;
            before.is_composable |= notes.iter().any(|note| &**note == "Composable");
            let Some(word) = self.word_at(0).cloned() else {
                return Ok(before);
            };
            let is_kind = BEGINS.contains(&&*word);
            // `fun interface`
            let is_fun = &*word == "fun" && self.word_at(1).is_some_and(|w| &**w == "interface");
            // `value: Int` is a parameter with this name.
            let goes_on = self.word_at(1).is_some() || self.is_sign_at(1, "@");
            if (is_kind && !is_fun) || !MODIFIERS.contains(&&*word) || !goes_on {
                return Ok(before);
            }
            self.step();
            before.words.push(word);
        }
    }

    pub(super) fn local(&mut self) -> Read<Step> {
        let before = self.before()?;
        self.declaration(before)
    }

    fn declaration(&mut self, before: Before) -> Read<Step> {
        let line = self.line();
        let Some(word) = self.word_at(0).cloned() else {
            return self.wrong("expected a declaration");
        };
        match &*word {
            "val" | "var" => {
                self.step();
                self.variable(line)
            }
            "fun" => {
                self.step();
                let mut function = self.function(line)?;
                function.is_composable = before.is_composable;
                Ok(Step::Function(Rc::new(function)))
            }
            "class" | "interface" | "object" => {
                self.step();
                let sort = match &*word {
                    "interface" => Sort::Interface,
                    "object" => Sort::Object,
                    _ if before.has("enum") => Sort::Enum,
                    _ if before.has("data") || before.has("value") => Sort::Data,
                    _ => Sort::Class,
                };
                let name = if sort == Sort::Object && self.word_at(0).is_none() {
                    "Companion".into()
                } else {
                    self.name()?
                };
                let mut class = self.class(name, sort, line)?;
                class.is_inner = before.has("inner");
                Ok(Step::Class(Rc::new(class)))
            }
            _ => self.wrong("expected a declaration"),
        }
    }

    fn variable(&mut self, line: u32) -> Read<Step> {
        self.notes()?;
        if self.is_sign("(") {
            let names = self.parts()?;
            self.sign("=")?;
            return Ok(Step::Parts(names, self.expr()?));
        }
        if self.is_sign("<") {
            self.type_params()?;
        }
        let (on, name) = self.name_on()?;
        let mut variable = Variable {
            name,
            on,
            ty: None,
            value: None,
            by: None,
            getter: None,
            setter: None,
            file: self.file,
            line,
        };
        if self.take_sign(":") {
            variable.ty = Some(self.ty()?);
        }
        self.bounds()?;
        if self.take_sign("=") {
            variable.value = Some(self.expr()?);
        } else if self.take_word("by") {
            variable.by = Some(self.expr()?);
        }
        self.accessors(&mut variable)?;
        Ok(Step::Variable(Rc::new(variable)))
    }

    /// `get() = …` and `private set` after a property.
    fn accessors(&mut self, variable: &mut Variable) -> Read<()> {
        for _ in 0..2 {
            let at = self.at;
            self.take_sign(";");
            let before = self.before()?;
            let is_get = self.is_word("get");
            let ends = |reader: &Self| {
                let next = reader.token(1);
                reader.is_sign_at(1, "(") || next.first || matches!(next.tok, Tok::Sign("}" | ";"))
            };
            if !(is_get || self.is_word("set")) || !ends(self) {
                self.at = at;
                return Ok(());
            }
            let line = self.line();
            self.step();
            if !self.is_sign("(") || self.new_line() {
                continue;
            }
            let mut function = Function {
                name: if is_get { "get" } else { "set" }.into(),
                file: self.file,
                line,
                is_composable: before.is_composable,
                ..Function::default()
            };
            self.step();
            function.params = self.list(")", |reader| {
                Ok(Param {
                    names: Names::One(reader.name()?),
                    ty: if reader.take_sign(":") {
                        reader.ty()?
                    } else {
                        Type::default()
                    },
                    default: None,
                    many: false,
                    is_property: false,
                })
            })?;
            if self.take_sign(":") {
                self.ty()?;
            }
            function.result.clone_from(&variable.ty);
            self.body(&mut function)?;
            if is_get {
                variable.getter = Some(Rc::new(function));
            } else {
                variable.setter = Some(Rc::new(function));
            }
        }
        Ok(())
    }

    /// `name`, or `Type<X>.name` for something that is added to a type.
    fn name_on(&mut self) -> Read<(Option<Type>, Name)> {
        let on = self.guess(|reader| {
            let mut ty;
            if reader.is_sign("(") {
                // `(suspend () -> T).run()`
                ty = reader.ty()?;
                reader.sign(".")?;
            } else {
                let mut path = vec![reader.name()?];
                let mut args = Vec::new();
                loop {
                    if reader.is_sign("<") {
                        args = reader.type_args()?;
                    }
                    let maybe = reader.take_sign("?.");
                    if !maybe {
                        reader.take_sign("?");
                        reader.sign(".")?;
                    }
                    let is_last = !reader.is_sign_at(1, ".")
                        && !reader.is_sign_at(1, "?.")
                        && !(reader.is_sign_at(1, "<") && reader.is_sign_at(4, "."));
                    if is_last {
                        ty = Type {
                            name: path.pop().unwrap_or_default(),
                            args,
                            nullable: maybe,
                        };
                        break;
                    }
                    path.push(reader.name()?);
                }
            }
            ty.nullable |= false;
            Ok(ty)
        });
        Ok((on, self.name()?))
    }

    /// `<T : Any, reified R>`
    fn type_params(&mut self) -> Read<()> {
        self.sign("<")?;
        self.list(">", |reader| {
            reader.ty()?;
            if reader.take_sign(":") {
                reader.ty()?;
            }
            Ok(())
        })?;
        Ok(())
    }

    /// `where T : Any`
    fn bounds(&mut self) -> Read<()> {
        if self.take_word("where") {
            loop {
                self.name()?;
                self.sign(":")?;
                self.ty()?;
                if !self.take_sign(",") {
                    break;
                }
            }
        }
        Ok(())
    }

    /// `(a, _, b: Int)`
    pub(super) fn parts(&mut self) -> Read<Vec<Option<Name>>> {
        self.sign("(")?;
        self.list(")", |reader| {
            reader.notes()?;
            let name = reader.name()?;
            if reader.take_sign(":") {
                reader.ty()?;
            }
            Ok((&*name != "_").then_some(name))
        })
    }

    pub(super) fn params(&mut self) -> Read<Vec<Param>> {
        self.sign("(")?;
        self.list(")", |reader| {
            let before = reader.before()?;
            let is_property = reader.take_word("val") || reader.take_word("var");
            let name = reader.name()?;
            let ty = if reader.take_sign(":") {
                reader.ty()?
            } else {
                Type::default()
            };
            let default = if reader.take_sign("=") {
                Some(reader.expr()?)
            } else {
                None
            };
            Ok(Param {
                names: Names::One(name),
                ty,
                default,
                many: before.has("vararg"),
                is_property,
            })
        })
    }

    /// After `fun`.
    pub(super) fn function(&mut self, line: u32) -> Read<Function> {
        if self.is_sign("<") {
            self.type_params()?;
        }
        let mut function = Function {
            file: self.file,
            line,
            ..Function::default()
        };
        if !self.is_sign("(") {
            (function.on, function.name) = self.name_on()?;
        }
        if self.is_sign("<") {
            self.type_params()?;
        }
        function.params = self.params()?;
        if self.take_sign(":") {
            function.result = Some(self.ty()?);
        }
        self.bounds()?;
        self.body(&mut function)?;
        function.end = self.line_before();
        Ok(function)
    }

    fn body(&mut self, function: &mut Function) -> Read<()> {
        if self.take_sign("=") {
            let value = self.expr()?;
            function.body = Some([Step::Value(value)].into());
            function.gives_last = true;
        } else if self.is_sign("{") {
            let at = self.at;
            match self.block() {
                Ok(steps) => function.body = Some(steps),
                Err(wrong) => {
                    if self.guessing {
                        return Err(wrong);
                    }
                    // Only this function is lost.
                    self.at = at;
                    self.loose = false;
                    self.skip_brackets();
                    function.body = Some([].into());
                }
            }
        }
        function.end = self.line_before();
        Ok(())
    }

    /// The steps between `{` and `}`.
    pub(super) fn block(&mut self) -> Read<Rc<[Step]>> {
        self.sign("{")?;
        self.within(false, |reader| reader.steps())
    }

    // ---- classes ----

    /// After the name of a class, or after `object` without one.
    pub(super) fn class(&mut self, name: Name, sort: Sort, line: u32) -> Read<Class> {
        let mut class = Class {
            name,
            sort,
            file: self.file,
            line,
            ..Class::default()
        };
        if self.is_sign("<") {
            self.type_params()?;
        }
        let at = self.at;
        self.before()?;
        if !self.take_word("constructor") {
            self.at = at;
        }
        if self.is_sign("(") && sort != Sort::Object {
            class.params = self.params()?;
        }
        if self.take_sign(":") {
            loop {
                class.above.push(self.above()?);
                if !self.take_sign(",") {
                    break;
                }
            }
        }
        self.bounds()?;
        if self.is_sign("{") {
            self.step();
            self.within(false, |reader| {
                if sort == Sort::Enum {
                    reader.entries(&mut class)?;
                }
                reader.members(&mut class);
                Ok(())
            })?;
        }
        class.end = self.line_before();
        Ok(class)
    }

    fn above(&mut self) -> Read<Above> {
        let ty = self.ty()?;
        let args = if self.is_sign("(") && !self.new_line() {
            self.args()?
        } else {
            Vec::new()
        };
        let by = if self.take_word("by") {
            Some(self.expr_before_body()?)
        } else {
            None
        };
        Ok(Above { ty, args, by })
    }

    fn entries(&mut self, class: &mut Class) -> Read<()> {
        while !self.is_sign("}") && !self.take_sign(";") {
            self.notes()?;
            let line = self.line();
            let name = self.name()?;
            let args = if self.is_sign("(") {
                self.args()?
            } else {
                Vec::new()
            };
            let body = if self.is_sign("{") {
                Some(Rc::new(self.class(name.clone(), Sort::Class, line)?))
            } else {
                None
            };
            class.entries.push(Entry { name, args, body });
            if !self.take_sign(",") {
                self.take_sign(";");
                break;
            }
        }
        Ok(())
    }

    /// Up to the last `}`. A member with a mistake is stepped over.
    fn members(&mut self, class: &mut Class) {
        loop {
            if self.take_sign("}") || self.is_end() {
                return;
            }
            let from = self.at;
            if self.member(class).is_err() || self.at == from {
                self.at = self.at.max(from + 1);
                while !self.is_end() && !self.is_sign("}") {
                    if self.token(0).first && self.is_declaration() {
                        break;
                    }
                    if self.is_sign("{") {
                        self.skip_brackets();
                    } else {
                        self.step();
                    }
                }
                self.loose = false;
            }
        }
    }

    fn member(&mut self, class: &mut Class) -> Read<()> {
        if self.take_sign(";") {
            return Ok(());
        }
        let before = self.before()?;
        if self.is_word("init") && self.is_sign_at(1, "{") {
            self.step();
            class.members.push(Member::Init(self.block()?));
            return Ok(());
        }
        if self.take_word("constructor") {
            let params = self.params()?;
            let mut given = Vec::new();
            if self.take_sign(":") && (self.take_word("this") || self.take_word("super")) {
                given = self.args()?;
            }
            let body = if self.is_sign("{") {
                self.block()?
            } else {
                [].into()
            };
            class.makers.push(Maker {
                params,
                given,
                body,
            });
            return Ok(());
        }
        if self.take_word("typealias") {
            self.name()?;
            self.sign("=")?;
            self.ty()?;
            return Ok(());
        }
        let is_companion = before.has("companion");
        match self.declaration(before)? {
            Step::Function(function) => class.functions.push(function),
            Step::Variable(variable) => class.members.push(Member::Variable(variable)),
            Step::Class(inner) if is_companion => class.companion = Some(inner),
            Step::Class(inner) => class.classes.push(inner),
            Step::Value(_) | Step::Parts(..) => {}
        }
        Ok(())
    }
}
