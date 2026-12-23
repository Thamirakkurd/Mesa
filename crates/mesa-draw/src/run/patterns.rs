//! Whether a value fits a pattern, and the names it gets there.

use std::rc::Rc;

use super::value::{Fields, Value};
use super::{Leave, Ran, Run, Scope};
use crate::ast::{Arm, Name, Pattern};

impl Run {
    /// Bind the names of `pattern` in `scope`. `false`: `value` does not fit.
    pub(super) fn bind(
        &mut self,
        pattern: &Pattern,
        value: &Value,
        scope: &Rc<Scope>,
    ) -> Result<bool, Leave> {
        // `match *state` looks at what is in the state.
        if let (Value::Signal(slot), false) = (value, matches!(pattern, Pattern::Bind(..))) {
            let inside = slot.borrow().clone();
            return self.bind(pattern, &inside, scope);
        }
        Ok(match pattern {
            Pattern::Any | Pattern::Rest => true,
            Pattern::Bind(name, inner) => {
                let fits = match inner {
                    Some(inner) => self.bind(inner, value, scope)?,
                    None => true,
                };
                scope.put(name, value.clone());
                fits
            }
            Pattern::Value(wanted) => {
                let wanted = self.eval(wanted, scope)?;
                wanted.same(value)
            }
            Pattern::Range(from, to, closed) => {
                let mut fits = !value.is_unknown();
                if let Some(from) = from {
                    fits &= self.eval(from, scope)?.order(value).is_le();
                }
                if let Some(to) = to {
                    let order = value.order(&self.eval(to, scope)?);
                    fits &= order.is_lt() || (*closed && order.is_eq());
                }
                fits
            }
            Pattern::Path(path) => match value {
                Value::Variant(_, name, _) if &**name == path.last() => true,
                Value::Variant(..) | Value::Unknown(_) => false,
                _ => self.path_value(path, scope)?.same(value),
            },
            Pattern::Tuple(all) => match value {
                Value::Tuple(items) => {
                    let items = items.borrow().clone();
                    self.bind_all(all, &items, scope)?
                }
                // `|(a, b)|` of something that nobody knows
                Value::Unknown(_) => {
                    for one in all {
                        self.bind(one, value, scope)?;
                    }
                    true
                }
                _ => all.is_empty(),
            },
            Pattern::List(all) => match value {
                Value::List(items) => {
                    let items = items.borrow().clone();
                    self.bind_all(all, &items, scope)?
                }
                _ => false,
            },
            Pattern::Variant(path, all) => match value {
                Value::Variant(_, name, held) if &**name == path.last() => {
                    let held: Vec<Value> = held.borrow().iter().map(|(_, v)| v.clone()).collect();
                    self.bind_all(all, &held, scope)?
                }
                Value::Struct(kind, held) if &*kind.name == path.last() => {
                    let held: Vec<Value> = held.borrow().iter().map(|(_, v)| v.clone()).collect();
                    self.bind_all(all, &held, scope)?
                }
                _ => false,
            },
            Pattern::Fields(path, all) => match value {
                Value::Variant(_, name, held) if &**name == path.last() => {
                    self.bind_fields(all, held, scope)?
                }
                Value::Struct(_, held) => self.bind_fields(all, held, scope)?,
                _ => false,
            },
            Pattern::Or(all) => {
                for one in all {
                    if self.bind(one, value, scope)? {
                        return Ok(true);
                    }
                }
                false
            }
        })
    }

    fn bind_all(
        &mut self,
        patterns: &[Pattern],
        values: &[Value],
        scope: &Rc<Scope>,
    ) -> Result<bool, Leave> {
        let is_rest = |pattern: &Pattern| {
            matches!(pattern, Pattern::Rest)
                || matches!(pattern, Pattern::Bind(_, Some(inner)) if matches!(**inner, Pattern::Rest))
        };
        let Some(rest) = patterns.iter().position(is_rest) else {
            if patterns.len() != values.len() {
                return Ok(false);
            }
            for (pattern, value) in patterns.iter().zip(values) {
                if !self.bind(pattern, value, scope)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        };
        let after = patterns.len() - rest - 1;
        if values.len() < rest + after {
            return Ok(false);
        }
        let (front, others) = values.split_at(rest);
        let (middle, back) = others.split_at(others.len() - after);
        if let Pattern::Bind(name, _) = &patterns[rest] {
            scope.put(name, Value::list(middle.to_vec()));
        }
        let ends = patterns[..rest].iter().zip(front);
        for (pattern, value) in ends.chain(patterns[rest + 1..].iter().zip(back)) {
            if !self.bind(pattern, value, scope)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn bind_fields(
        &mut self,
        patterns: &[(Name, Pattern)],
        held: &Fields,
        scope: &Rc<Scope>,
    ) -> Result<bool, Leave> {
        for (name, pattern) in patterns {
            let found = {
                let held = held.borrow();
                let found = held.iter().find(|(field, _)| field == name);
                found.map(|(_, value)| value.clone())
            };
            let value = found.unwrap_or_else(|| Value::Unknown(name.clone()));
            if !self.bind(pattern, &value, scope)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The first arm that fits.
    pub(super) fn choose(&mut self, value: &Value, arms: &[Arm], scope: &Rc<Scope>) -> Ran {
        for arm in arms {
            let inner = Scope::inside(scope);
            if !self.bind(&arm.pattern, value, &inner)? {
                continue;
            }
            if let Some(guard) = &arm.guard {
                if !self.eval(guard, &inner)?.is_true() {
                    continue;
                }
            }
            return self.eval(&arm.body, &inner);
        }
        // Nobody knows the value: the last arm is mostly the ordinary case.
        match arms.last().filter(|_| value.is_unknown()) {
            Some(arm) => self.eval(&arm.body, &Scope::inside(scope)),
            None => Ok(Value::Unit),
        }
    }
}
