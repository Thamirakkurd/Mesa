//! Kotlin as a tree.

use std::rc::Rc;

pub type Name = Rc<str>;

/// `Map<String, List<Int>>?`. The last word of the path is the name; `fn` for a function.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Type {
    pub name: Name,
    pub args: Vec<Type>,
    pub nullable: bool,
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: Kind,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub enum Piece {
    Words(Name),
    Value(Expr),
}

/// What is given to a function.
#[derive(Debug, Clone)]
pub struct Arg {
    pub name: Option<Name>,
    pub value: Expr,
    /// `*list`
    pub spread: bool,
}

#[derive(Debug, Clone)]
pub struct Call {
    pub on: Expr,
    pub types: Vec<Type>,
    pub args: Vec<Arg>,
    /// The last one stands behind the brackets: `Column { … }`.
    pub trailing: bool,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Char(char),
    Text(Name),
    Template(Vec<Piece>),
    Name(Name),
    This(Option<Name>),
    Super,
    /// `true`: only if there is something, as in `a?.b`.
    Member(Box<Expr>, Name, bool),
    Call(Box<Call>),
    Index(Box<Expr>, Vec<Expr>),
    Unary(&'static str, Box<Expr>),
    /// `x++`: by how much, and whether the new value counts.
    Step(Box<Expr>, i64, bool),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    /// `a to b`
    Infix(Box<Expr>, Name, Box<Expr>),
    Sure(Box<Expr>),
    Assign(&'static str, Box<Expr>, Box<Expr>),
    If(Box<Expr>, Box<Expr>, Option<Box<Expr>>),
    When(Box<When>),
    Try(Box<Try>),
    Is(Box<Expr>, Type, bool),
    As(Box<Expr>, Type, bool),
    In(Box<Expr>, Box<Expr>, bool),
    Lambda(Rc<Function>),
    /// `object : Listener { … }`
    Object(Rc<Class>),
    Block(Rc<[Step]>),
    Return(Option<Box<Expr>>, Option<Name>),
    Break(Option<Name>),
    Continue(Option<Name>),
    Throw(Box<Expr>),
    /// `::name`, `String::trim`, `Home::class`
    Reference(Option<Box<Expr>>, Name),
    For(Box<For>),
    /// The label, the condition and what is done. `true`: do it once before asking.
    While(Option<Name>, Box<Expr>, Box<Expr>, bool),
}

#[derive(Debug, Clone)]
pub struct When {
    /// `when (val x = …)`
    pub name: Option<Name>,
    pub subject: Option<Expr>,
    pub arms: Vec<Arm>,
}

#[derive(Debug, Clone)]
pub struct Arm {
    /// Without any: `else`.
    pub tests: Vec<Test>,
    pub body: Expr,
}

#[derive(Debug, Clone)]
pub enum Test {
    Value(Expr),
    Is(Type, bool),
    In(Expr, bool),
}

#[derive(Debug, Clone)]
pub struct Try {
    pub body: Expr,
    pub catches: Vec<(Name, Type, Expr)>,
    pub finally: Option<Expr>,
}

#[derive(Debug, Clone)]
pub struct For {
    pub label: Option<Name>,
    pub names: Names,
    pub from: Expr,
    pub body: Expr,
}

/// One name, or several for the parts of a value. `_` is `None`.
#[derive(Debug, Clone, PartialEq)]
pub enum Names {
    One(Name),
    Parts(Vec<Option<Name>>),
}

#[derive(Debug, Clone)]
pub enum Step {
    Value(Expr),
    Variable(Rc<Variable>),
    Parts(Vec<Option<Name>>, Expr),
    Function(Rc<Function>),
    Class(Rc<Class>),
}

#[derive(Debug, Clone)]
pub struct Param {
    pub names: Names,
    pub ty: Type,
    pub default: Option<Expr>,
    pub many: bool,
    /// `val` or `var` in the brackets of a class.
    pub is_property: bool,
}

impl Param {
    pub fn name(&self) -> &str {
        match &self.names {
            Names::One(name) => name,
            Names::Parts(_) => "",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Function {
    pub name: Name,
    /// `fun Modifier.glass()`
    pub on: Option<Type>,
    pub params: Vec<Param>,
    pub result: Option<Type>,
    /// `None`: it comes from outside, or from a class that builds on this one.
    pub body: Option<Rc<[Step]>>,
    /// The last step is the result: a lambda, or `fun a() = b`.
    pub gives_last: bool,
    pub is_lambda: bool,
    pub is_composable: bool,
    pub file: u32,
    pub line: u32,
    pub end: u32,
}

#[derive(Debug, Clone)]
pub struct Variable {
    pub name: Name,
    pub on: Option<Type>,
    pub ty: Option<Type>,
    pub value: Option<Expr>,
    /// `by lazy { … }`
    pub by: Option<Expr>,
    pub getter: Option<Rc<Function>>,
    pub setter: Option<Rc<Function>>,
    pub file: u32,
    pub line: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Class,
    Data,
    Interface,
    /// There is one of it.
    Object,
    Enum,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: Name,
    pub args: Vec<Arg>,
    pub body: Option<Rc<Class>>,
}

#[derive(Debug, Clone)]
pub enum Member {
    Variable(Rc<Variable>),
    Init(Rc<[Step]>),
}

#[derive(Debug, Clone)]
pub struct Above {
    pub ty: Type,
    pub args: Vec<Arg>,
    /// `: Repo by other`
    pub by: Option<Expr>,
}

#[derive(Debug, Clone, Default)]
pub struct Class {
    pub name: Name,
    pub sort: Sort,
    pub is_inner: bool,
    pub params: Vec<Param>,
    /// `constructor(…) : this(…) { … }`: its parameters, what it gives to the first one, its steps.
    pub makers: Vec<Maker>,
    pub above: Vec<Above>,
    pub entries: Vec<Entry>,
    /// Properties and `init`, in their order.
    pub members: Vec<Member>,
    pub functions: Vec<Rc<Function>>,
    pub classes: Vec<Rc<Class>>,
    pub companion: Option<Rc<Class>>,
    pub file: u32,
    pub line: u32,
    pub end: u32,
}

#[derive(Debug, Clone)]
pub struct Maker {
    pub params: Vec<Param>,
    pub given: Vec<Arg>,
    pub body: Rc<[Step]>,
}

#[derive(Debug, Clone, Default)]
pub struct File {
    pub package: Name,
    /// The name here, and the whole path.
    pub imports: Vec<(Name, Name)>,
    pub functions: Vec<Rc<Function>>,
    pub variables: Vec<Rc<Variable>>,
    pub classes: Vec<Rc<Class>>,
    pub aliases: Vec<(Name, Type)>,
}
