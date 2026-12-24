//! All files of an app together, and which thing a name means.

use std::collections::HashMap;
use std::rc::Rc;

use crate::kotlin::ast::{Class, File, Function, Name, Type, Variable};

/// Things of the same name in several files.
type Named<T> = HashMap<Name, Vec<(u32, Rc<T>)>>;

#[derive(Default)]
pub struct Program {
    /// The path of each file.
    pub files: Vec<String>,
    packages: Vec<Name>,
    imports: HashMap<(u32, Name), Name>,
    functions: Named<Function>,
    /// `fun Modifier.glass()`
    added: Named<Function>,
    variables: Named<Variable>,
    added_variables: Named<Variable>,
    classes: Named<Class>,
    aliases: HashMap<Name, Type>,
    /// The class around a class.
    around: HashMap<*const Class, Rc<Class>>,
    /// The functions of each file, for finding them by their lines.
    in_file: HashMap<u32, Vec<Rc<Function>>>,
}

impl Program {
    pub fn add(&mut self, path: &str, file: File) {
        let number = self.files.len() as u32;
        self.files.push(path.to_owned());
        self.packages.push(file.package);
        for (name, path) in file.imports {
            self.imports.insert((number, name), path);
        }
        self.aliases.extend(file.aliases);
        for function in file.functions {
            self.in_file
                .entry(number)
                .or_default()
                .push(function.clone());
            let all = if function.on.is_some() {
                &mut self.added
            } else {
                &mut self.functions
            };
            put(all, &function.name, number, &function);
        }
        for variable in file.variables {
            let all = if variable.on.is_some() {
                &mut self.added_variables
            } else {
                &mut self.variables
            };
            put(all, &variable.name, number, &variable);
        }
        for class in file.classes {
            self.add_class(number, &class);
        }
    }

    fn add_class(&mut self, file: u32, class: &Rc<Class>) {
        put(&mut self.classes, &class.name, file, class);
        let own = self.in_file.entry(file).or_default();
        own.extend(class.functions.iter().cloned());
        // Things that a class adds to others can be seen in it only. Hardly any two are the same.
        for function in class.functions.iter().filter(|one| one.on.is_some()) {
            put(&mut self.added, &function.name, file, function);
        }
        for inner in class.classes.iter().chain(&class.companion) {
            self.around.insert(Rc::as_ptr(inner), class.clone());
            self.add_class(file, inner);
        }
    }

    /// The class around this one.
    pub fn around(&self, class: &Rc<Class>) -> Option<&Rc<Class>> {
        self.around.get(&Rc::as_ptr(class))
    }

    /// The path that `name` was imported from.
    pub fn import(&self, name: &str, file: u32) -> Option<&Name> {
        self.imports.get(&(file, name.into()))
    }

    /// Whether the app has files in this package. The first word of the path can be missing.
    pub fn has_package(&self, path: &str) -> bool {
        self.packages.iter().any(|known| {
            known
                .strip_suffix(path)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
    }

    /// Which one `name` means in the file `from`: its own, an imported one, one of the same
    /// package, or any.
    fn choose<'a, T>(&self, all: &'a [(u32, Rc<T>)], name: &str, from: u32) -> Option<&'a Rc<T>> {
        if all.len() < 2 {
            return all.first().map(|(_, one)| one);
        }
        if let Some((_, own)) = all.iter().find(|(file, _)| *file == from) {
            return Some(own);
        }
        let package = |file: &u32| self.packages.get(*file as usize).map_or("", |p| p);
        if let Some(path) = self.import(name, from) {
            let fits = |file: &u32| {
                let package = package(file);
                if path.starts_with(package) {
                    package.len()
                } else {
                    0
                }
            };
            let best = all.iter().max_by_key(|(file, _)| fits(file));
            return best.map(|(_, one)| one);
        }
        let mine = package(&from);
        let near = all.iter().find(|(file, _)| package(file) == mine);
        near.or(all.first()).map(|(_, one)| one)
    }

    /// `import a.b as c`: `c` is `b`.
    fn real_name<'a>(&'a self, name: &'a str, from: u32) -> &'a str {
        let path = self.import(name, from);
        path.map_or(name, |path| path.rsplit('.').next().unwrap_or(name))
    }

    /// The functions with a name, the best one first.
    pub fn functions(&self, name: &str, from: u32) -> Vec<Rc<Function>> {
        self.all_of(&self.functions, name, from)
    }

    /// The functions that are added to types.
    pub fn added(&self, name: &str, from: u32) -> Vec<Rc<Function>> {
        self.all_of(&self.added, name, from)
    }

    pub fn added_variables(&self, name: &str, from: u32) -> Vec<Rc<Variable>> {
        self.all_of(&self.added_variables, name, from)
    }

    fn all_of<T>(&self, all: &Named<T>, name: &str, from: u32) -> Vec<Rc<T>> {
        let name = self.real_name(name, from);
        let Some(all) = all.get(name) else {
            return Vec::new();
        };
        let Some(best) = self.choose(all, name, from) else {
            return Vec::new();
        };
        let others = all.iter().filter(|(_, one)| !Rc::ptr_eq(one, best));
        let mut found = vec![best.clone()];
        found.extend(others.map(|(_, one)| one.clone()));
        found
    }

    pub fn variable(&self, name: &str, from: u32) -> Option<&Rc<Variable>> {
        let name = self.real_name(name, from);
        self.choose(self.variables.get(name)?, name, from)
    }

    pub fn class(&self, name: &str, from: u32) -> Option<&Rc<Class>> {
        let name = self.real_name(name, from);
        self.choose(self.classes.get(name)?, name, from)
    }

    pub fn classes(&self) -> impl Iterator<Item = &Rc<Class>> {
        self.classes.values().flatten().map(|(_, class)| class)
    }

    pub fn all_functions(&self) -> impl Iterator<Item = &Rc<Function>> {
        self.functions.values().flatten().map(|(_, one)| one)
    }

    pub fn alias(&self, name: &str) -> Option<&Type> {
        self.aliases.get(name)
    }

    /// The function that stands at `line` of a file.
    pub fn at(&self, path: &str, line: u32) -> Option<&Rc<Function>> {
        let file = self.files.iter().position(|known| known == path)?;
        let all = self.in_file.get(&(file as u32))?.iter();
        all.filter(|function| (function.line..=function.end).contains(&line))
            .min_by_key(|function| function.end - function.line)
    }
}

fn put<T>(all: &mut Named<T>, name: &Name, file: u32, one: &Rc<T>) {
    let named = all.entry(name.clone()).or_default();
    named.push((file, one.clone()));
}
