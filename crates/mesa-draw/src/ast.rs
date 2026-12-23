//! What the readers of the languages have in common: a program as a tree.

use std::rc::Rc;

pub type Name = Rc<str>;

/// Where something stands in the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Place {
    pub file: u32,
    pub line: u32,
}

/// `Vec<Option<String>>` is `Vec` with one argument. References are left out.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Type {
    /// The last word of the path. `(` for a tuple, `[` for a list, `fn` for anything callable.
    pub name: Name,
    pub args: Vec<Type>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    pub words: Vec<Name>,
    /// The types of `name::<T>`.
    pub types: Vec<Type>,
}

impl Path {
    pub fn last(&self) -> &str {
        self.words.last().map_or("", |word| word)
    }
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: Kind,
    pub place: Place,
}

/// Part of a string with values in it.
#[derive(Debug, Clone)]
pub enum Piece {
    Text(Name),
    /// A value and how it is to be written: `{x:.1}` has `.1`.
    Value(Box<Expr>, Name),
    /// The next argument, as in `format!("{}", x)`, or that of a number.
    Argument(Option<usize>, Name),
}

#[derive(Debug, Clone)]
pub enum Kind {
    Bool(bool),
    Int(i64),
    Float(f64),
    Char(char),
    Text(Name),
    /// A string with values in it.
    Format(Vec<Piece>, Vec<Expr>),
    Path(Path),
    Unary(&'static str, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    /// `=` and `+=`, `-=` …
    Assign(&'static str, Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Method(Box<Expr>, Name, Vec<Type>, Vec<Expr>),
    Field(Box<Expr>, Name),
    Index(Box<Expr>, Box<Expr>),
    If(Box<Expr>, Box<Expr>, Option<Box<Expr>>),
    /// `let pattern = value` inside a condition.
    Let(Box<Pattern>, Box<Expr>),
    Match(Box<Expr>, Vec<Arm>),
    Block(Vec<Step>),
    Closure(Rc<Function>),
    /// Work that is done beside, such as `async { … }`.
    Later(Rc<Function>),
    For(Box<Pattern>, Box<Expr>, Box<Expr>),
    While(Box<Expr>, Box<Expr>),
    Struct(Path, Vec<(Name, Expr)>, Option<Box<Expr>>),
    Tuple(Vec<Expr>),
    List(Vec<Expr>),
    /// `[value; count]`
    Repeat(Box<Expr>, Box<Expr>),
    /// From, to, and whether the end belongs to it.
    Range(Option<Box<Expr>>, Option<Box<Expr>>, bool),
    /// `value?`
    Try(Box<Expr>),
    Cast(Box<Expr>, Type),
    Matches(Box<Expr>, Box<Pattern>, Option<Box<Expr>>),
    Return(Option<Box<Expr>>),
    Break(Option<Box<Expr>>),
    Continue,
    /// Something to see.
    View(Vec<View>),
    /// A macro or a piece of code that only does something outside the interface.
    Other(Name),
}

/// Something to see, or a rule that says what there is to see.
#[derive(Debug, Clone)]
pub enum View {
    Text(Expr),
    Element(Box<Element>),
    /// Any expression that gives something to see.
    Value(Expr),
    If(Expr, Vec<View>, Vec<View>),
    For(Pattern, Expr, Vec<View>),
}

#[derive(Debug, Clone)]
pub struct Element {
    pub name: Path,
    /// `div` and `button` are elements of the page, `TabBar` is a part of the app.
    pub is_part: bool,
    pub attributes: Vec<(Name, Expr)>,
    pub children: Vec<View>,
    pub place: Place,
}

#[derive(Debug, Clone)]
pub struct Arm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
}

/// `let pattern: ty = value else { other };`
#[derive(Debug, Clone)]
pub struct Binding {
    pub pattern: Pattern,
    pub ty: Option<Type>,
    pub value: Option<Expr>,
    pub other: Option<Expr>,
}

#[derive(Debug, Clone)]
pub enum Step {
    Let(Box<Binding>),
    /// The value of the last step without a `;` is the value of the block.
    Value(Expr),
    Do(Expr),
    Item(Item),
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Any,
    /// `..`
    Rest,
    Bind(Name, Option<Box<Pattern>>),
    Value(Expr),
    Range(Option<Expr>, Option<Expr>, bool),
    Path(Path),
    Tuple(Vec<Pattern>),
    List(Vec<Pattern>),
    /// `Some(x)`
    Variant(Path, Vec<Pattern>),
    /// `Session { id, title: name, .. }`
    Fields(Path, Vec<(Name, Pattern)>),
    Or(Vec<Pattern>),
}

#[derive(Debug, Clone)]
pub struct Function {
    pub name: Name,
    pub params: Vec<(Pattern, Type)>,
    pub result: Type,
    /// `None`: it comes from outside.
    pub body: Option<Expr>,
    /// What it is called in the scripts of the app, as in `myMap.draw`.
    pub script: Option<Name>,
    /// It is a part of the interface.
    pub is_part: bool,
    pub place: Place,
    /// Its last line.
    pub end: u32,
}

#[derive(Debug, Clone)]
pub struct Structure {
    pub name: Name,
    /// The fields of a tuple are called `0`, `1` …
    pub fields: Vec<(Name, Type)>,
}

#[derive(Debug, Clone)]
pub struct Variant {
    pub name: Name,
    pub fields: Vec<(Name, Type)>,
    pub named: bool,
    pub is_default: bool,
}

#[derive(Debug, Clone)]
pub struct Choice {
    pub name: Name,
    pub variants: Vec<Variant>,
}

#[derive(Debug, Clone)]
pub enum Item {
    Function(Rc<Function>),
    Structure(Rc<Structure>),
    Choice(Rc<Choice>),
    Constant(Name, Type, Rc<Expr>),
    /// Functions and constants that belong to a type, and the trait they are for.
    Methods(Name, Option<Path>, Vec<Item>),
    /// The name here, and the path it stands for.
    Use(Name, Path),
    Module(Name, Vec<Item>),
    Alias(Name, Type),
}
