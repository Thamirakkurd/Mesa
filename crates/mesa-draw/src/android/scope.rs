//! The variables that can be seen from one place.

use std::cell::RefCell;
use std::rc::Rc;

use super::value::{Field, Val};
use crate::kotlin::ast::Name;

pub struct Scope {
    vars: RefCell<Vec<(Name, Rc<RefCell<Field>>)>>,
    /// What `this` is here, and the name with which it can be asked for from further inside.
    pub this: Option<(Name, Val)>,
    pub around: Option<Rc<Scope>>,
    /// The file that the code here is from.
    pub file: u32,
}

impl Scope {
    pub fn new(file: u32, around: Option<Rc<Scope>>) -> Rc<Self> {
        Rc::new(Self {
            vars: RefCell::default(),
            this: None,
            around,
            file,
        })
    }

    pub fn inside(around: &Rc<Self>) -> Rc<Self> {
        Self::new(around.file, Some(around.clone()))
    }

    pub fn with_this(file: u32, name: &Name, this: Val, around: Option<Rc<Self>>) -> Rc<Self> {
        Rc::new(Self {
            vars: RefCell::default(),
            this: Some((name.clone(), this)),
            around,
            file,
        })
    }

    pub fn put(&self, name: &Name, value: Val) {
        self.put_by(name, value, false);
    }

    pub fn put_by(&self, name: &Name, value: Val, by: bool) {
        let field = Rc::new(RefCell::new(Field { value, by }));
        self.vars.borrow_mut().push((name.clone(), field));
    }

    /// The nearest variable of this name. Kotlin looks for all of them before it asks what
    /// `this` has: in `Person().apply { name = name }` both are the variable outside.
    pub fn local(&self, name: &str) -> Option<Rc<RefCell<Field>>> {
        let mut at = Some(self);
        while let Some(here) = at {
            if let Some(field) = here.own(name) {
                return Some(field);
            }
            at = here.around.as_deref();
        }
        None
    }

    /// One of the variables of this place itself.
    pub fn own(&self, name: &str) -> Option<Rc<RefCell<Field>>> {
        let vars = self.vars.borrow();
        let found = vars.iter().rev().find(|(known, _)| **known == *name);
        found.map(|(_, field)| field.clone())
    }
}
