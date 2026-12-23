//! What stands inside `rsx! { … }`.

use super::{word_expr, Parser, Read, Tok};
use crate::ast::{Element, Expr, Kind, Name, View};

impl Parser {
    /// Everything up to `end`.
    pub(super) fn views(&mut self, end: &str) -> Read<Vec<View>> {
        let mut all = Vec::new();
        while !self.eat(end) {
            if self.eat(",") {
                continue;
            }
            all.push(self.view()?);
        }
        Ok(all)
    }

    fn view(&mut self) -> Read<View> {
        match self.tok().clone() {
            Tok::Text(_) => Ok(View::Text(self.shown_text()?)),
            Tok::Sign("{") => Ok(View::Value(self.block()?)),
            Tok::Word(word) => match &*word {
                "if" => self.view_condition(),
                "for" => {
                    self.at += 1;
                    let pattern = self.pattern()?;
                    if !self.eat_word("in") {
                        return self.fail("expected in");
                    }
                    let from = self.head()?;
                    self.want("{")?;
                    Ok(View::For(pattern, from, self.views("}")?))
                }
                "match" => Ok(View::Value(self.expr()?)),
                _ => self.element(),
            },
            _ => self.fail("expected something to see"),
        }
    }

    fn view_condition(&mut self) -> Read<View> {
        self.at += 1;
        let head = self.head()?;
        self.want("{")?;
        let then = self.views("}")?;
        let mut other = Vec::new();
        if self.eat_word("else") {
            if self.is_word("if") {
                other.push(self.view_condition()?);
            } else {
                self.want("{")?;
                other = self.views("}")?;
            }
        }
        Ok(View::If(head, then, other))
    }

    fn element(&mut self) -> Read<View> {
        let place = self.place();
        let name = self.path()?;
        let is_part = name.words.len() > 1 || name.last().starts_with(char::is_uppercase);
        let mut element = Element {
            name,
            is_part,
            attributes: Vec::new(),
            children: Vec::new(),
            place,
        };
        self.want("{")?;
        while !self.eat("}") {
            if self.eat(",") {
                continue;
            }
            if self.eat("..") {
                self.expr()?;
                continue;
            }
            if let Some(attribute) = self.attribute()? {
                element.attributes.push(attribute);
            } else {
                element.children.push(self.view()?);
            }
        }
        Ok(View::Element(Box::new(element)))
    }

    /// `class: "…"`, or the name of a variable that is called like the attribute.
    fn attribute(&mut self) -> Read<Option<(Name, Expr)>> {
        let name = match self.tok() {
            Tok::Word(name) | Tok::Text(name) => name.clone(),
            _ => return Ok(None),
        };
        let place = self.place();
        let is_text = matches!(self.tok(), Tok::Text(_));
        match self.ahead(1) {
            Tok::Sign(":") => self.at += 2,
            Tok::Sign("," | "}") if !is_text => {
                self.at += 1;
                return Ok(Some((name.clone(), word_expr(&name, place))));
            }
            _ => return Ok(None),
        }
        Ok(Some((name, self.attribute_value()?)))
    }

    fn attribute_value(&mut self) -> Read<Expr> {
        if matches!(self.tok(), Tok::Text(_))
            && matches!(
                self.ahead(1),
                Tok::Sign("," | "}") | Tok::Word(_) | Tok::Text(_)
            )
        {
            return self.shown_text();
        }
        // `if x { "a" }` : strings inside may have values in them too.
        let from = self.at;
        let mut value = self.expr()?;
        if self.tokens[from..self.at]
            .iter()
            .any(|token| matches!(token.tok, Tok::Text(_)))
        {
            self.fill_texts(&mut value)?;
        }
        Ok(value)
    }

    /// In the branches of an `if` that is an attribute, `"{x}"` stands for a value.
    fn fill_texts(&mut self, value: &mut Expr) -> Read<()> {
        match &mut value.kind {
            Kind::Text(text) if text.contains('{') => {
                let pieces = self.pieces(&text.clone(), value.place)?;
                value.kind = Kind::Format(pieces, Vec::new());
            }
            Kind::If(_, then, other) => {
                self.fill_last(then)?;
                if let Some(other) = other {
                    self.fill_texts(other)?;
                    self.fill_last(other)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn fill_last(&mut self, block: &mut Expr) -> Read<()> {
        if let Kind::Block(steps) = &mut block.kind {
            if let Some(crate::ast::Step::Value(last)) = steps.last_mut() {
                self.fill_texts(last)?;
            }
        }
        Ok(())
    }
}
