//! Views that get what is in them from the app: lists with their adapters, and fragments.

use std::rc::Rc;

use super::super::run::{set_part, Leave, Run};
use super::super::scope::Scope;
use super::super::value::{changed, Args, Object, Val};
use super::{find, flag, set, set_field, view_of};

/// More rows than this are never on a page.
const MOST_ROWS: i64 = 40;

fn put(object: &Rc<Object>, name: &str, value: Val) {
    if !object.set(name, value.clone()) {
        object.add(&name.into(), value, false);
    }
}

fn field(on: &Val, name: &str) -> Option<Val> {
    match on {
        Val::Object(object) => object.field(name).map(|field| field.value),
        _ => None,
    }
}

impl Run {
    fn ask_app(&mut self, on: &Val, name: &str, args: Vec<Val>) -> Result<Val, Leave> {
        self.method(on, name, Args::of(args), &Scope::new(0, None))
    }

    fn has(&self, on: &Val, name: &str, count: usize) -> bool {
        matches!(on, Val::Object(object) if self.function_of(object, name, count).is_some())
    }

    /// The rows of a list, each as a view.
    pub(super) fn rows(&mut self, list: &Val) -> Result<Vec<Val>, Leave> {
        let Some(view) = view_of(list) else {
            return Ok(Vec::new());
        };
        let adapter = view.part("adapter").unwrap_or(Val::Null);
        if adapter.is_thing("ConcatAdapter") {
            let mut all = Vec::new();
            for one in adapter
                .part("all")
                .and_then(|all| all.items())
                .unwrap_or_default()
            {
                all.extend(self.rows_of(list, &view, &one, "")?);
            }
            return Ok(all);
        }
        self.rows_of(list, &view, &adapter, "")
    }

    fn rows_of(
        &mut self,
        list: &Val,
        view: &Val,
        adapter: &Val,
        key: &str,
    ) -> Result<Vec<Val>, Leave> {
        if let Some(items) = adapter.part("items").and_then(|all| all.items()) {
            return Ok(self.plain_rows(view, adapter, &items));
        }
        if !matches!(adapter, Val::Object(_)) {
            return self.example_rows(view);
        }
        let current = field(adapter, "currentList").and_then(|all| all.items());
        let count = if self.has(adapter, "getItemCount", 0) {
            self.ask_app(adapter, "getItemCount", Vec::new())?
                .int()
                .unwrap_or(0)
        } else if self.has(adapter, "getCount", 0) {
            self.ask_app(adapter, "getCount", Vec::new())?
                .int()
                .unwrap_or(0)
        } else if let Some(count) = field(adapter, "itemCount").and_then(|n| n.int()) {
            count
        } else {
            current.map_or(0, |all| all.len() as i64)
        };
        let is_pages = flag(view, "pages") == Some(true);
        let now = view.part("currentItem").and_then(|n| n.int()).unwrap_or(0);
        let mut rows = Vec::new();
        for at in 0..count.clamp(0, MOST_ROWS) {
            if is_pages && at != now {
                continue;
            }
            // `FragmentStateAdapter`
            if self.has(adapter, "createFragment", 1) {
                let name = format!("page {at}");
                let known = field(adapter, &name);
                let page = match known {
                    Some(page) => page,
                    None => {
                        let page = self.ask_app(adapter, "createFragment", vec![Val::Int(at)])?;
                        if let Val::Object(object) = adapter {
                            put(object, &name, page.clone());
                        }
                        page
                    }
                };
                rows.extend(self.fragment_view(&page)?);
                continue;
            }
            if self.has(adapter, "getView", 3) {
                let row = self.ask_app(
                    adapter,
                    "getView",
                    vec![Val::Int(at), Val::Null, list.clone()],
                )?;
                rows.push(row);
                continue;
            }
            let kind = if self.has(adapter, "getItemViewType", 1) {
                self.ask_app(adapter, "getItemViewType", vec![Val::Int(at)])?
            } else {
                Val::Int(0)
            };
            let name = format!("holder {key}{at} {}", kind.shown());
            let holder = match view.part(&name) {
                Some(holder) => holder,
                None => {
                    let made =
                        self.ask_app(adapter, "onCreateViewHolder", vec![list.clone(), kind])?;
                    set(view, &name, made.clone());
                    made
                }
            };
            if let Val::Object(object) = &holder {
                for part in [
                    "adapterPosition",
                    "bindingAdapterPosition",
                    "absoluteAdapterPosition",
                    "layoutPosition",
                ] {
                    put(object, part, Val::Int(at));
                }
            }
            self.ask_app(
                adapter,
                "onBindViewHolder",
                vec![holder.clone(), Val::Int(at)],
            )?;
            if let Some(row) = field(&holder, "itemView") {
                set(&row, "parent", list.clone());
                rows.push(row);
            }
        }
        Ok(rows)
    }

    /// `ArrayAdapter(context, layout, items)`: a line of words for each.
    fn plain_rows(&mut self, view: &Val, adapter: &Val, items: &[Val]) -> Vec<Val> {
        let layout = adapter.part("layout");
        let mut rows = Vec::new();
        for (at, item) in items.iter().take(MOST_ROWS as usize).enumerate() {
            let own = layout
                .as_ref()
                .filter(|layout| matches!(layout, Val::Lib(path) if path.starts_with("R.layout.")));
            let own = own.and_then(|layout| self.inflated(layout, None, false).ok());
            let own = own.filter(|made| view_of(made).is_some());
            let Some(row) = own.or_else(|| self.new_view("TextView")) else {
                continue;
            };
            let words = self.words_of(item);
            let is_text =
                |view: &Val| matches!(view, Val::Thing(thing) if &*thing.kind == "TextView");
            if let Some(label) = find(&row, &is_text) {
                set(&label, "text", Val::text(words));
            }
            if layout.as_ref().is_none_or(
                |layout| !matches!(layout, Val::Lib(path) if path.starts_with("R.layout.")),
            ) {
                set(&row, "textSize", Val::Float(16.0));
                for side in ["paddingStart", "paddingEnd"] {
                    set(&row, side, Val::Int(48));
                }
                set(&row, "minHeight", Val::Int(144));
                set(&row, "gravity", Val::Int(0x10));
            }
            if let Some(who) = view.part("onItemClick") {
                let what = vec![
                    ("what", Val::text("row")),
                    ("work", who),
                    ("list", view.clone()),
                    ("row", row.clone()),
                    ("number", Val::Int(at as i64)),
                ];
                set(&row, "touch", Val::thing("Touch", what));
            }
            rows.push(row);
        }
        rows
    }

    /// Without an adapter there is what the layout file shows in Android Studio.
    fn example_rows(&mut self, view: &Val) -> Result<Vec<Val>, Leave> {
        let Some(name) = view.part("example") else {
            return Ok(Vec::new());
        };
        let layout = Val::Lib(format!("R.layout.{}", name.shown()).into());
        let mut rows = Vec::new();
        for _ in 0..4 {
            rows.push(self.inflated(&layout, None, false)?);
        }
        Ok(rows)
    }

    /// `LinearLayoutManager(context)`, `ArrayAdapter(context, layout, items)`
    pub(crate) fn list_call(&mut self, name: &str, args: &Args) -> Option<Val> {
        Some(match name {
            "LinearLayoutManager"
            | "GridLayoutManager"
            | "StaggeredGridLayoutManager"
            | "FlexboxLayoutManager" => {
                let given = args.named(match name {
                    "GridLayoutManager" => "context spanCount orientation reverseLayout",
                    "StaggeredGridLayoutManager" => "spanCount orientation",
                    _ => "context orientation reverseLayout",
                });
                let down = Val::Int(1);
                let fields = vec![
                    (
                        "spanCount",
                        given.get("spanCount").cloned().unwrap_or(Val::Int(1)),
                    ),
                    (
                        "orientation",
                        given.get("orientation").cloned().unwrap_or(down),
                    ),
                    ("stackFromEnd", Val::Bool(false)),
                ];
                Val::thing(name, fields)
            }
            "ArrayAdapter" => {
                let items = args
                    .values()
                    .into_iter()
                    .rev()
                    .find(|value| value.items().is_some());
                let items = items.and_then(|items| items.items()).unwrap_or_default();
                Val::thing(
                    "ArrayAdapter",
                    vec![("items", Val::list(items)), ("layout", args.at(1))],
                )
            }
            "ConcatAdapter" => Val::thing("ConcatAdapter", vec![("all", Val::list(args.values()))]),
            "TabLayoutMediator" => {
                let given = args.named("tabs pager autoRefresh smoothScroll strategy");
                let fields = vec![
                    ("tabs", given.val("tabs")),
                    ("pager", given.val("pager")),
                    ("strategy", args.last()),
                ];
                Val::thing("TabLayoutMediator", fields)
            }
            _ => return None,
        })
    }

    /// Tabs that belong to the pages of a pager.
    pub(crate) fn join_tabs(&mut self, on: &Val) -> Result<(), Leave> {
        let part = |name: &str| on.part(name).unwrap_or(Val::Null);
        let (tabs, pager) = (part("tabs"), part("pager"));
        let Some(view) = view_of(&pager) else {
            return Ok(());
        };
        let adapter = view.part("adapter").unwrap_or(Val::Null);
        let count = if self.has(&adapter, "getItemCount", 0) {
            self.ask_app(&adapter, "getItemCount", Vec::new())?
                .int()
                .unwrap_or(0)
        } else {
            0
        };
        set(&tabs, "children", Val::list(Vec::new()));
        set(&tabs, "pager", pager.clone());
        for at in 0..count.clamp(0, 20) {
            let tab = super::dialog::new_item();
            self.ask_tab(&part("strategy"), &tab, at)?;
            self.view_method(&tabs, "addTab", &Args::of(vec![tab]))?;
        }
        Ok(())
    }

    fn ask_tab(&mut self, strategy: &Val, tab: &Val, at: i64) -> Result<(), Leave> {
        self.tell(
            strategy,
            "onConfigureTab",
            Args::of(vec![tab.clone(), Val::Int(at)]),
        )?;
        Ok(())
    }

    /// What a class of the app can ask of the adapter it builds on.
    pub(crate) fn adapter_method(&mut self, on: &Val, name: &str, args: &Args) -> Option<Val> {
        let Val::Object(object) = on else {
            return None;
        };
        Some(match name {
            _ if name.starts_with("notify") => Val::Unit,
            "submitList" => {
                put(object, "currentList", args.first());
                if args.len() > 1 {
                    self.put_off(args.at(1), None);
                }
                Val::Unit
            }
            "getItem" => {
                let all = field(on, "currentList")
                    .and_then(|all| all.items())
                    .unwrap_or_default();
                let at = usize::try_from(args.first().int().unwrap_or(0)).unwrap_or(0);
                all.get(at).cloned().unwrap_or(Val::Null)
            }
            "setHasStableIds" => Val::Unit,
            _ => return None,
        })
    }

    // ---- fragments ----

    /// The view of a fragment. It is made when it is asked for the first time.
    pub(super) fn fragment_view(&mut self, fragment: &Val) -> Result<Option<Val>, Leave> {
        let Val::Object(object) = fragment else {
            return Ok(None);
        };
        if let Some(known) = field(fragment, "view").filter(|known| !known.is_nothing()) {
            return Ok(Some(known));
        }
        let above = field(fragment, "a fragment").unwrap_or(Val::Null);
        for name in ["onAttach", "onCreate"] {
            if self.has(fragment, name, 1) {
                self.ask_app(fragment, name, vec![Val::Null])?;
            }
        }
        let inflater = || Val::Lib("LayoutInflater".into());
        let made = if self.has(fragment, "onCreateView", 3) {
            self.ask_app(
                fragment,
                "onCreateView",
                vec![inflater(), Val::Null, Val::Null],
            )?
        } else {
            let layout = above.part("layout").unwrap_or(Val::Null);
            self.inflated(&layout, None, false)?
        };
        if view_of(&made).is_none() {
            return Ok(None);
        }
        put(object, "view", made.clone());
        if self.has(fragment, "onViewCreated", 2) {
            if let Err(leave) =
                self.ask_app(fragment, "onViewCreated", vec![made.clone(), Val::Null])
            {
                self.note(&leave, &object.class.name);
            }
        }
        for name in ["onStart", "onResume"] {
            if self.has(fragment, name, 0) {
                self.ask_app(fragment, name, Vec::new())?;
            }
        }
        Ok(Some(made))
    }

    /// `<FragmentContainerView android:name="…"/>`
    pub(super) fn fragment_tag(
        &mut self,
        into: &Val,
        class: &str,
        graph: Option<&str>,
    ) -> Result<(), Leave> {
        if let Some(graph) = graph.and_then(|graph| graph.rsplit('/').next()) {
            let fields = vec![
                ("graph", Val::text(graph)),
                ("into", into.clone()),
                ("stack", Val::list(Vec::new())),
                ("follows", Val::list(Vec::new())),
            ];
            let nav = Val::thing("Navigator", fields);
            self.views.nav = Some(nav.clone());
            let resources = self.resources.clone();
            let first = resources
                .tag("navigation", graph)
                .and_then(|tag| Some(tag.get("startDestination")?.rsplit('/').next()?.to_owned()));
            if let Some(first) = first {
                self.go_to(&nav, &first)?;
            }
            return Ok(());
        }
        let program = self.program.clone();
        if let Some(class) = program.class(class, 0) {
            let made = self.make(class, Args::default(), None)?;
            self.put_fragment(into, &made)?;
        }
        Ok(())
    }

    fn put_fragment(&mut self, into: &Val, fragment: &Val) -> Result<(), Leave> {
        let view = self.fragment_view(fragment)?;
        set(into, "children", Val::list(Vec::new()));
        set(into, "fragment", fragment.clone());
        if let Some(view) = view {
            self.add_view(into, &Args::of(vec![view]));
        }
        Ok(())
    }

    /// Go to a page of the navigation graph: by its own name, or by that of an action.
    fn go_to(&mut self, nav: &Val, name: &str) -> Result<bool, Leave> {
        let graph = nav
            .part("graph")
            .map(|graph| graph.shown().to_string())
            .unwrap_or_default();
        let resources = self.resources.clone();
        let Some(tag) = resources.tag("navigation", &graph) else {
            return Ok(false);
        };
        let id = |one: &super::super::xml::Tag| {
            one.get("id")
                .and_then(|id| id.rsplit('/').next())
                .unwrap_or("")
                .to_owned()
        };
        let actions = tag.children.iter().flat_map(|page| page.children.iter());
        let action = actions
            .chain(&tag.children)
            .find(|one| &*one.name == "action" && id(one) == name);
        let to = action.and_then(|action| action.get("destination")?.rsplit('/').next());
        let to = to.unwrap_or(name).to_owned();
        let Some(page) = tag.children.iter().find(|one| id(one) == to) else {
            return Ok(false);
        };
        let class = page
            .get("name")
            .and_then(|name| name.rsplit('.').next())
            .unwrap_or("")
            .to_owned();
        let program = self.program.clone();
        let Some(class) = program.class(&class, 0) else {
            return Ok(false);
        };
        let made = self.make(class, Args::default(), None)?;
        let into = nav.part("into").unwrap_or(Val::Null);
        self.put_fragment(&into, &made)?;
        if let Some(Val::List(stack)) = nav.part("stack") {
            stack
                .borrow_mut()
                .push(Val::list(vec![Val::text(&to), made]));
        }
        let label = page
            .get("label")
            .map(|label| match label.strip_prefix("@string/") {
                Some(name) => self.resources.string(name).unwrap_or_default(),
                None => label.to_owned(),
            });
        // The bar at the bottom and the title follow.
        for one in nav
            .part("follows")
            .and_then(|all| all.items())
            .unwrap_or_default()
        {
            set(
                &one,
                "selectedItemId",
                Val::Lib(format!("R.id.{to}").into()),
            );
            if let Some(label) = &label {
                set(&one, "title", Val::text(label));
            }
        }
        Ok(true)
    }

    /// `findNavController().navigate(R.id.details)`
    pub(crate) fn nav_view_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        if !on.is_thing("Navigator") {
            return Ok(None);
        }
        Ok(Some(match name {
            "navigate" => {
                let to = super::id_name(&args.first());
                self.go_to(on, &to)?;
                Val::Unit
            }
            "navigateUp" | "popBackStack" => {
                let mut last = None;
                if let Some(Val::List(stack)) = on.part("stack") {
                    changed();
                    let mut stack = stack.borrow_mut();
                    if stack.len() > 1 {
                        stack.pop();
                        last = stack.last().and_then(|one| one.items()?.get(1).cloned());
                    }
                }
                let done = last.is_some();
                if let Some(fragment) = last {
                    let into = on.part("into").unwrap_or(Val::Null);
                    self.put_fragment(&into, &fragment)?;
                }
                Val::Bool(done)
            }
            "follow" => {
                if let Some(Val::List(all)) = on.part("follows") {
                    all.borrow_mut().push(args.first());
                }
                Val::Unit
            }
            "addOnDestinationChangedListener" => Val::Unit,
            _ => return Ok(None),
        }))
    }

    /// Going back on a screen of views. `false`: there is nowhere to go.
    pub(crate) fn views_back(&mut self) -> Result<bool, Leave> {
        if let Some(last) = self.views.open.last().cloned() {
            self.close_dialog(&last)?;
            return Ok(true);
        }
        if let Some(nav) = self.views.nav.clone() {
            let went = self.nav_view_method(&nav, "popBackStack", &Args::default())?;
            return Ok(went.is_some_and(|went| went.is_true()));
        }
        Ok(false)
    }

    /// `supportFragmentManager.beginTransaction()` and what is done with it.
    pub(crate) fn fragment_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let Val::Thing(thing) = on else {
            return Ok(None);
        };
        if &*thing.kind != "Fragments" {
            return Ok(None);
        }
        Ok(Some(match name {
            "add" | "replace" | "show" => {
                let ty = args.types.first().map(|ty| ty.name.clone());
                let fragment = args
                    .values()
                    .into_iter()
                    .find(|one| matches!(one, Val::Object(_)));
                let program = self.program.clone();
                let fragment = match (fragment, ty) {
                    (Some(fragment), _) => fragment,
                    // `replace<HomeFragment>(R.id.container)`
                    (None, Some(ty)) => match program.class(&ty, args.file) {
                        Some(class) => self.make(class, Args::default(), None)?,
                        None => return Ok(Some(on.clone())),
                    },
                    _ => return Ok(Some(on.clone())),
                };
                let into = match args
                    .values()
                    .iter()
                    .find(|one| matches!(one, Val::Lib(_) | Val::Int(_)))
                {
                    Some(id) => {
                        let root = self.ui.root.clone().unwrap_or(Val::Null);
                        self.find_by_id(&root, id)
                    }
                    None => field(&fragment, "into"),
                };
                if let (Some(into), Val::Object(object)) = (into, &fragment) {
                    put(object, "into", into.clone());
                    self.put_fragment(&into, &fragment)?;
                }
                on.clone()
            }
            "hide" | "remove" | "detach" => {
                if let Some(into) = field(&args.first(), "into") {
                    set(&into, "children", Val::list(Vec::new()));
                }
                on.clone()
            }
            "commit" | "commitNow" | "transaction" if args.last().is_function() => {
                self.call_on(&args.last(), Some(on.clone()), Args::of(vec![on.clone()]))?;
                Val::Unit
            }
            "findFragmentById" | "findFragmentByTag" => {
                let root = self.ui.root.clone().unwrap_or(Val::Null);
                let into = self
                    .find_by_id(&root, &args.first())
                    .and_then(|into| view_of(&into));
                let found = into.and_then(|into| into.part("fragment"));
                // The one that holds the pages of the navigation graph.
                found
                    .or_else(|| self.views.nav.clone())
                    .unwrap_or(Val::Null)
            }
            "popBackStack" => Val::Unit,
            "backStackEntryCount" => Val::Int(0),
            _ => on.clone(),
        }))
    }

    /// `R.id.nav_view.setupWithNavController(navController)`
    pub(crate) fn follow_pages(&mut self, bar: &Val) {
        let Some(nav) = self.views.nav.clone() else {
            return;
        };
        if let Some(Val::List(all)) = nav.part("follows") {
            all.borrow_mut().push(bar.clone());
        }
        set(bar, "navigator", nav.clone());
        let last = nav
            .part("stack")
            .and_then(|all| all.items()?.last().cloned());
        if let Some(now) = last.and_then(|one| one.items()?.first().cloned()) {
            set(
                bar,
                "selectedItemId",
                Val::Lib(format!("R.id.{}", now.shown()).into()),
            );
        }
    }

    /// Something in a list, a bar or a row of tabs was touched.
    pub(crate) fn part_touched(&mut self, what: &Val) -> Result<(), Leave> {
        let part = |name: &str| what.part(name).unwrap_or(Val::Null);
        match &*part("what").shown() {
            "row" => {
                let args = vec![part("list"), part("row"), part("number"), part("number")];
                self.tell(&part("work"), "onItemClick", Args::of(args))?;
            }
            "bar" => {
                let (bar, item) = (part("list"), part("item"));
                let id = item.part("itemId").unwrap_or(Val::Null);
                set(&bar, "selectedItemId", id.clone());
                if let Some(nav) = view_of(&bar).and_then(|bar| bar.part("navigator")) {
                    self.go_to(&nav, &super::id_name(&id))?;
                    return Ok(());
                }
                let view = view_of(&bar).unwrap_or(Val::Null);
                self.menu_touched(&view, &item)?;
            }
            "tab" => {
                let (bar, item) = (part("list"), part("item"));
                let at = item.part("position").unwrap_or(Val::Int(0));
                let Some(view) = view_of(&bar) else {
                    return Ok(());
                };
                set(&bar, "selection", at.clone());
                if let Some(pager) = view.part("pager") {
                    self.view_set(&pager, "currentItem", at)?;
                }
                if let Some(who) = view.part("onTabSelected") {
                    self.tell(&who, "onTabSelected", Args::of(vec![item]))?;
                }
            }
            "spinner" => {
                let list = part("list");
                let Some(view) = view_of(&list) else {
                    return Ok(());
                };
                let adapter = view.part("adapter").unwrap_or(Val::Null);
                let names = adapter
                    .part("items")
                    .unwrap_or_else(|| Val::list(Vec::new()));
                let dialog = super::dialog::new_dialog("sheet");
                set_field(&dialog, "items", names);
                set_field(&dialog, "onItem", Val::thing("Choice", vec![("of", list)]));
                changed();
                self.views.open.push(dialog);
            }
            _ => {}
        }
        Ok(())
    }

    /// A line of a spinner was chosen.
    pub(super) fn chosen(&mut self, choice: &Val, at: Val) -> Result<(), Leave> {
        let list = choice.part("of").unwrap_or(Val::Null);
        set(&list, "selection", at.clone());
        let who = view_of(&list).and_then(|view| view.part("onItemSelected"));
        if let Some(who) = who {
            let args = vec![list, Val::Null, at.clone(), at];
            self.tell(&who, "onItemSelected", Args::of(args))?;
        }
        Ok(())
    }

    pub(crate) fn tabs_done(&mut self, on: &Val) -> Result<Val, Leave> {
        self.join_tabs(on)?;
        if let Val::Thing(thing) = on {
            set_part(thing, "isAttached", Val::Bool(true));
        }
        Ok(Val::Unit)
    }
}
