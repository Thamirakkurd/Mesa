//! Reads Kotlin.

pub mod ast;
mod declare;
mod express;
mod lex;

use self::ast::{File, Name, Type};
use self::lex::{Tok, Token};

/// A piece of code that was stepped over.
pub struct Unclear {
    pub line: u32,
    pub why: String,
}

/// What stands in one file, and what could not be read.
pub fn read(file: u32, text: &str) -> (File, Vec<Unclear>) {
    let mut reader = Reader::new(file, lex::tokens(text, 1));
    let read = reader.file();
    (read, reader.unclear)
}

/// Something is not as expected. Where and what is in `Reader::unclear`.
struct Wrong;

type Read<T> = Result<T, Wrong>;

struct Reader {
    tokens: Vec<Token>,
    at: usize,
    file: u32,
    /// Inside of round brackets the ends of lines mean nothing.
    loose: bool,
    /// In a guess, a mistake is no mistake.
    guessing: bool,
    unclear: Vec<Unclear>,
}

impl Reader {
    fn new(file: u32, tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            at: 0,
            file,
            loose: false,
            guessing: false,
            unclear: Vec::new(),
        }
    }

    fn token(&self, ahead: usize) -> &Token {
        let last = self.tokens.len() - 1;
        &self.tokens[(self.at + ahead).min(last)]
    }

    fn tok(&self) -> &Tok {
        &self.token(0).tok
    }

    fn line(&self) -> u32 {
        self.token(0).line
    }

    /// The line of the token before.
    fn line_before(&self) -> u32 {
        self.tokens[self.at.saturating_sub(1)].line
    }

    fn is_end(&self) -> bool {
        *self.tok() == Tok::End
    }

    /// The next token begins a new line, and that matters here.
    fn new_line(&self) -> bool {
        self.token(0).first && !self.loose
    }

    fn step(&mut self) {
        self.at = (self.at + 1).min(self.tokens.len() - 1);
    }

    fn is_sign_at(&self, ahead: usize, sign: &str) -> bool {
        matches!(&self.token(ahead).tok, Tok::Sign(found) if *found == sign)
    }

    fn is_sign(&self, sign: &str) -> bool {
        self.is_sign_at(0, sign)
    }

    fn word_at(&self, ahead: usize) -> Option<&Name> {
        match &self.token(ahead).tok {
            Tok::Word(word) => Some(word),
            _ => None,
        }
    }

    fn is_word(&self, word: &str) -> bool {
        self.word_at(0).is_some_and(|found| **found == *word)
    }

    fn take_sign(&mut self, sign: &str) -> bool {
        let found = self.is_sign(sign);
        if found {
            self.step();
        }
        found
    }

    fn take_word(&mut self, word: &str) -> bool {
        let found = self.is_word(word);
        if found {
            self.step();
        }
        found
    }

    fn wrong<T>(&mut self, why: &str) -> Read<T> {
        if !self.guessing {
            let line = self.line();
            let why = format!("{why}, not {:?}", self.tok());
            self.unclear.push(Unclear { line, why });
        }
        Err(Wrong)
    }

    fn sign(&mut self, sign: &str) -> Read<()> {
        if self.take_sign(sign) {
            return Ok(());
        }
        self.wrong(&format!("expected `{sign}`"))
    }

    fn name(&mut self) -> Read<Name> {
        let Some(name) = self.word_at(0).cloned() else {
            return self.wrong("expected a name");
        };
        self.step();
        Ok(name)
    }

    /// Try to read something. If it does not work out, nothing has happened.
    fn guess<T>(&mut self, read: impl FnOnce(&mut Self) -> Read<T>) -> Option<T> {
        let (at, loose, guessing) = (self.at, self.loose, self.guessing);
        self.guessing = true;
        let found = read(self).ok();
        self.guessing = guessing;
        if found.is_none() {
            self.at = at;
            self.loose = loose;
        }
        found
    }

    /// Read something between brackets that are already open, with or without meaning in the
    /// ends of lines.
    fn within<T>(&mut self, loose: bool, read: impl FnOnce(&mut Self) -> Read<T>) -> Read<T> {
        let before = std::mem::replace(&mut self.loose, loose);
        let found = read(self);
        self.loose = before;
        found
    }

    /// Things between commas, up to the closing bracket.
    fn list<T>(&mut self, end: &str, mut one: impl FnMut(&mut Self) -> Read<T>) -> Read<Vec<T>> {
        self.within(true, |reader| {
            let mut all = Vec::new();
            while !reader.take_sign(end) {
                all.push(one(reader)?);
                if !reader.take_sign(",") {
                    reader.sign(end)?;
                    break;
                }
            }
            Ok(all)
        })
    }

    /// `@Composable`, `@OptIn(X::class)`. The names of all of them.
    fn notes(&mut self) -> Read<Vec<Name>> {
        let mut all = Vec::new();
        while self.is_sign("@") {
            self.step();
            if self.take_sign("[") {
                while !self.take_sign("]") {
                    self.step();
                }
                continue;
            }
            let mut name = self.name()?;
            while self.is_sign(":") || self.is_sign(".") {
                self.step();
                name = self.name()?;
            }
            if self.is_sign("<") {
                self.type_args()?;
            }
            // `@Composable (Int) -> Unit` is a type with a note, `@Note(1)` has something in it.
            if self.is_sign("(") && self.token(0).glued {
                self.skip_brackets();
            }
            all.push(name);
        }
        Ok(all)
    }

    /// From an opening bracket to behind the closing one.
    fn skip_brackets(&mut self) {
        let mut deep = 0;
        while !self.is_end() {
            match self.tok() {
                Tok::Sign("(" | "{" | "[") => deep += 1,
                Tok::Sign(")" | "}" | "]") => deep -= 1,
                _ => {}
            }
            self.step();
            if deep <= 0 {
                return;
            }
        }
    }

    // ---- types ----

    fn type_args(&mut self) -> Read<Vec<Type>> {
        self.sign("<")?;
        self.list(">", |reader| {
            if reader.take_sign("*") {
                return Ok(Type::default());
            }
            reader.ty()
        })
    }

    fn ty(&mut self) -> Read<Type> {
        self.notes()?;
        for word in ["suspend", "in", "out", "reified", "dynamic"] {
            if self.is_word(word) && !self.is_sign_at(1, ".") {
                self.step();
                self.notes()?;
            }
        }
        let mut ty = if self.is_sign("(") {
            self.step();
            let inside = self.list(")", |reader| {
                if reader.word_at(0).is_some() && reader.is_sign_at(1, ":") {
                    reader.step();
                    reader.step();
                }
                reader.ty()
            })?;
            if self.take_sign("->") {
                self.function_type(inside)?
            } else {
                match inside.into_iter().next() {
                    Some(inside) => inside,
                    None => return self.wrong("expected a type"),
                }
            }
        } else {
            let mut name = self.name()?;
            let mut args = Vec::new();
            loop {
                if self.is_sign("<") {
                    args = self.type_args()?;
                }
                // `Modifier.() -> Unit` has the type of `this` before the dot.
                if !self.is_sign(".") || self.is_sign_at(1, "(") {
                    break;
                }
                self.step();
                name = self.name()?;
            }
            Type {
                name,
                args,
                nullable: false,
            }
        };
        while self.is_sign("?") && !self.new_line() {
            self.step();
            ty.nullable = true;
        }
        if self.is_sign(".") && self.is_sign_at(1, "(") {
            self.step();
            self.step();
            let mut inside = self.list(")", |reader| {
                if reader.word_at(0).is_some() && reader.is_sign_at(1, ":") {
                    reader.step();
                    reader.step();
                }
                reader.ty()
            })?;
            self.sign("->")?;
            inside.insert(0, ty);
            ty = self.function_type(inside)?;
            ty.name = "fn.".into();
        }
        if self.is_sign("&") && self.word_at(1).is_some() {
            // `T & Any`
            self.step();
            self.step();
        }
        Ok(ty)
    }

    /// The parameters, and the result as the last.
    fn function_type(&mut self, mut args: Vec<Type>) -> Read<Type> {
        args.push(self.ty()?);
        Ok(Type {
            name: "fn".into(),
            args,
            nullable: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::ast::{Kind, Step};
    use super::*;

    const CODE: &str = r#"
@file:OptIn(ExperimentalApi::class)
package com.shop.ui

import com.shop.data.Item
import com.shop.data.Store as Shop

typealias Click = (Item) -> Unit

enum class Tab(val title: String) { Home("Home"), Cart("Cart") { override fun icon() = 1 }; open fun icon(): Int = 0 }

sealed interface State {
    data object Loading : State
    data class Ready(val items: List<Item>, val note: String? = null) : State
}

private val Round = RoundedCornerShape(12.dp)

class Model @Inject constructor(private val repo: Repo<Item>) : ViewModel(), Listener by repo where T : Any {
    private val _state = MutableStateFlow<State>(State.Loading)
    val state: StateFlow<State> = _state.asStateFlow()
    var count by mutableStateOf(0)
        private set
    val isEmpty: Boolean get() = count == 0
    lateinit var name: String
    init { viewModelScope.launch { load(1, *others) } }
    companion object { const val MAX = 10 }
    fun load(
        page: Int,
    ) = try { repo.load(page) } catch (_: Exception) { null } finally { done() }
}

@Composable
fun Modifier.glass(shape: Shape = Round, onClick: (() -> Unit)? = null, block: @Composable BoxScope.(Int) -> Unit): Modifier = this
    .clip(shape)
    .let { base -> if (onClick != null) base.clickable { onClick() } else base }

fun main() {
    val (a, _) = pair ?: return
    var x = if (a < 3 && b > 4) 1 else -2
    x += 1; x++
    val list = items.filter { it.price > 3 }.map { (id, name) -> id to name }
    outer@ for ((i, v) in list.withIndex()) { if (i == 3) continue@outer }
    when (val s = state) {
        is State.Ready, null -> s.items
        !in 1..3 -> { }
        else -> return@main
    }
    val text = "a ${if (x > 1) "b" else "c"} $x"
    val f = remember<Int?> { mutableStateOf<String?>(null) }
    val l = object : Listener { override fun on(x: Int) { y = x } }
    foo(a = 1, b = { 2 }) { x, y: Int -> x + y }
    a.b?.c!!.d[1, 2] = ::main
    val r = (a
        + b) as? String ?: "x"
    listOf<Int>().size
    -1
    if (a)
        b()
    else
        c()
    do { x-- } while (x > 0)
}
"#;

    #[test]
    fn a_file_with_everything() {
        let (file, unclear) = read(0, CODE);
        let why: Vec<String> = unclear
            .iter()
            .map(|u| format!("{}: {}", u.line, u.why))
            .collect();
        assert!(why.is_empty(), "{why:?}");
        assert_eq!(&*file.package, "com.shop.ui");
        assert_eq!(&*file.imports[1].0, "Shop");
        let names: Vec<&str> = file.classes.iter().map(|class| &*class.name).collect();
        assert_eq!(names, ["Tab", "State", "Model"]);
        assert_eq!(file.classes[0].entries.len(), 2);
        assert_eq!(file.classes[1].classes.len(), 2);
        let model = &file.classes[2];
        assert_eq!(model.members.len(), 6);
        assert!(model.companion.is_some());
        let glass = &file.functions[0];
        assert!(glass.is_composable);
        assert_eq!(&*glass.on.as_ref().expect("Modifier").name, "Modifier");
        assert_eq!(glass.params.len(), 3);
        let main = file.functions[1].body.as_ref().expect("body");
        assert_eq!(main.len(), 17);
        assert!(
            matches!(&main[14], Step::Value(value) if matches!(value.kind, Kind::Unary("-", _)))
        );
    }
}
