//! All files of an app together, and which thing a name means.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::{Choice, Expr, Function, Item, Name, Path, Pattern, Structure, Type};

/// Things of the same name in several files.
type Named<T> = HashMap<Name, Vec<(u32, T)>>;
/// Things that belong to a type, by its name and their own.
type Belonging<T> = HashMap<(Name, Name), Vec<(u32, T)>>;
/// Its type and its value.
type Constant = (Type, Rc<Expr>);

#[derive(Default)]
pub struct Program {
    /// The path of each file.
    pub files: Vec<String>,
    functions: Named<Rc<Function>>,
    structures: Named<Rc<Structure>>,
    choices: Named<Rc<Choice>>,
    constants: Named<Constant>,
    aliases: Named<Type>,
    methods: Belonging<Rc<Function>>,
    belonging: Belonging<Constant>,
    /// `impl fmt::Display for X`
    written: Named<Rc<Function>>,
    imports: HashMap<(u32, Name), Path>,
    /// Functions that make a value of a type out of one other: `fn view(from: Message) -> View`.
    makers: Named<Rc<Function>>,
    /// The functions of each file.
    in_file: HashMap<u32, Vec<Rc<Function>>>,
}

impl Program {
    /// Take in the items of one file.
    pub fn add(&mut self, path: &str, items: Vec<Item>) {
        let file = self.files.len() as u32;
        self.files.push(path.to_owned());
        self.add_items(file, items);
    }

    fn add_items(&mut self, file: u32, items: Vec<Item>) {
        for item in items {
            match item {
                Item::Function(f) => {
                    self.in_file.entry(file).or_default().push(f.clone());
                    self.keep_maker(file, &f, &f.result.name);
                    put(&mut self.functions, f.name.clone(), file, f);
                }
                Item::Structure(s) => put(&mut self.structures, s.name.clone(), file, s),
                Item::Choice(c) => put(&mut self.choices, c.name.clone(), file, c),
                Item::Constant(name, ty, value) => {
                    put(&mut self.constants, name, file, (ty, value));
                }
                Item::Alias(name, ty) => put(&mut self.aliases, name, file, ty),
                Item::Use(name, path) => {
                    self.imports.insert((file, name), path);
                }
                Item::Module(_, items) => self.add_items(file, items),
                Item::Methods(ty, of, items) => self.add_methods(file, &ty, of.as_ref(), items),
            }
        }
    }

    fn add_methods(&mut self, file: u32, ty: &Name, of: Option<&Path>, items: Vec<Item>) {
        let of = of.map_or("", Path::last);
        for item in items {
            match item {
                Item::Function(f) if of == "Display" => {
                    put(&mut self.written, ty.clone(), file, f);
                }
                // Debug and others have the same names for something else.
                Item::Function(_) if matches!(of, "Debug" | "Serialize" | "Deserialize") => {}
                Item::Function(f) => {
                    self.in_file.entry(file).or_default().push(f.clone());
                    if matches!(&*f.result.name, "Self") || f.result.name == *ty {
                        self.keep_maker(file, &f, ty);
                    }
                    put(&mut self.methods, (ty.clone(), f.name.clone()), file, f);
                }
                Item::Constant(name, kind, value) => {
                    put(&mut self.belonging, (ty.clone(), name), file, (kind, value));
                }
                _ => {}
            }
        }
    }

    fn keep_maker(&mut self, file: u32, f: &Rc<Function>, makes: &Name) {
        let [(pattern, from)] = &f.params[..] else {
            return;
        };
        let is_self = matches!(pattern, Pattern::Bind(name, _) if &**name == "self");
        if !is_self && f.body.is_some() && from.name != *makes && !makes.is_empty() {
            put(&mut self.makers, makes.clone(), file, f.clone());
        }
    }

    /// What makes a `ty` out of another structure of the app.
    pub fn maker(&self, ty: &str) -> Option<&Rc<Function>> {
        let of_structure =
            |(file, f): &&(u32, Rc<Function>)| self.structure(&f.params[0].1.name, *file).is_some();
        Some(&self.makers.get(ty)?.iter().find(of_structure)?.1)
    }

    /// The one that `name` means in the file `from`: one of its own, an imported one, or any.
    fn choose<'a, T>(&self, all: &'a [(u32, T)], name: &str, from: u32) -> Option<&'a (u32, T)> {
        if all.len() < 2 {
            return all.first();
        }
        if let Some(own) = all.iter().find(|(file, _)| *file == from) {
            return Some(own);
        }
        let import = self.imports.get(&(from, Name::from(name)))?;
        let fits = |file: u32| {
            let path = &self.files[file as usize];
            let words = import.words.iter();
            words.filter(|word| path.contains(&***word)).count()
        };
        all.iter().max_by_key(|(file, _)| fits(*file))
    }

    pub fn function(&self, name: &str, from: u32) -> Option<&Rc<Function>> {
        let name = self.real_name(name, from);
        let all = self.functions.get(&*name)?;
        Some(&self.choose(all, &name, from)?.1)
    }

    pub fn structure(&self, name: &str, from: u32) -> Option<(u32, &Rc<Structure>)> {
        let name = self.real_name(name, from);
        let found = self.choose(self.structures.get(&*name)?, &name, from)?;
        Some((found.0, &found.1))
    }

    pub fn choice(&self, name: &str, from: u32) -> Option<(u32, &Rc<Choice>)> {
        let name = self.real_name(name, from);
        let found = self.choose(self.choices.get(&*name)?, &name, from)?;
        Some((found.0, &found.1))
    }

    pub fn constant(&self, name: &str, from: u32) -> Option<(u32, &Constant)> {
        let name = self.real_name(name, from);
        let found = self.choose(self.constants.get(&*name)?, &name, from)?;
        Some((found.0, &found.1))
    }

    pub fn alias(&self, name: &str, from: u32) -> Option<&Type> {
        let all = self.aliases.get(name)?;
        Some(&self.choose(all, name, from)?.1)
    }

    pub fn method(&self, ty: &str, name: &str, home: u32) -> Option<&Rc<Function>> {
        let all = self.methods.get(&(ty.into(), name.into()))?;
        Some(&self.choose(all, ty, home)?.1)
    }

    pub fn belonging(&self, ty: &str, name: &str, home: u32) -> Option<(u32, &Constant)> {
        let all = self.belonging.get(&(ty.into(), name.into()))?;
        let found = self.choose(all, ty, home)?;
        Some((found.0, &found.1))
    }

    /// How a type is written out, if the app says so itself.
    pub fn written(&self, ty: &str, home: u32) -> Option<&Rc<Function>> {
        Some(&self.choose(self.written.get(ty)?, ty, home)?.1)
    }

    /// `use a::b as c`: `c` is `b`.
    fn real_name(&self, name: &str, from: u32) -> Name {
        let import = self.imports.get(&(from, Name::from(name)));
        import.map_or_else(|| name.into(), |path| path.last().into())
    }

    /// The function that stands at `line` of a file.
    pub fn at(&self, path: &str, line: u32) -> Option<&Rc<Function>> {
        let file = self.files.iter().position(|known| known == path)?;
        let all = self.in_file.get(&(file as u32))?.iter();
        all.filter(|function| (function.place.line..=function.end).contains(&line))
            .min_by_key(|function| function.end - function.place.line)
    }

    /// The part with which the app starts.
    pub fn root(&self) -> Option<&Rc<Function>> {
        let parts = || {
            let all = self.functions.values().flatten();
            all.filter(|(_, function)| function.is_part)
        };
        let named = ["App", "app", "Root", "Main"];
        let main = named.iter().find_map(|name| {
            let found = parts().find(|(_, function)| *function.name == **name);
            found.map(|(_, function)| function)
        });
        main.or_else(|| parts().map(|(_, function)| function).next())
    }
}

fn put<K: std::hash::Hash + Eq, T>(
    all: &mut HashMap<K, Vec<(u32, T)>>,
    name: K,
    file: u32,
    one: T,
) {
    all.entry(name).or_default().push((file, one));
}
