//! Small apps, drawn from their code and used like a person uses them.

use std::fs;
use std::path::Path;

use mesa_draw::{App, NoApp};

const CARGO: &str = "[package]\nname = \"shop\"\n\n[dependencies]\ndioxus = \"0.7\"\n";

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("folder");
    write(dir.path(), "Cargo.toml", CARGO);
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("folders");
    fs::write(path, text).expect("file");
}

/// The page without where things come from.
fn page(app: &mut App) -> String {
    let page = app.page();
    let mut clean = String::new();
    let mut rest = page.as_str();
    while let Some(at) = rest.find(" data-src=\"") {
        clean.push_str(&rest[..at]);
        let after = &rest[at + 11..];
        rest = &after[after.find('"').expect("end") + 1..];
    }
    clean + rest
}

/// Tap on the element that `text` stands in.
fn tap(app: &mut App, text: &str) {
    let page = page(app);
    let before = &page[..page.find(text).expect(text)];
    let at = before.rfind("data-on-click=\"").expect("something to tap") + 15;
    let number = before[at..].split('"').next().expect("number");
    app.act(&[number.parse().expect("number")], "");
}

const SHOP: &str = r#"
use dioxus::prelude::*;

const PAGES: [(Page, &str); 2] = [(Page::Home, "Home"), (Page::Cart, "Cart")];

#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Page {
    #[default]
    Home,
    Cart,
}

#[derive(Clone, PartialEq, Default)]
struct Item {
    id: String,
    title: String,
    price: u32,
}

#[derive(Default)]
struct Shop {
    items: Vec<Item>,
}

impl Item {
    fn label(&self) -> String {
        format!("{} · {} IQD", self.title, self.price * 1000)
    }
}

fn main() {
    dioxus::launch(App);
}

#[component]
fn App() -> Element {
    let mut page = use_signal(Page::default);
    let mut count = use_signal(|| 0);
    let mut menu = use_signal(|| false);
    let shop = use_signal(Shop::default);
    rsx! {
        nav { class: "tabs",
            for (target, name) in PAGES {
                button {
                    class: if page() == target { "tab on" } else { "tab" },
                    onclick: move |_| page.set(target),
                    "{name}"
                }
            }
            button { onclick: move |_| menu.toggle(), "More" }
        }
        match page() {
            Page::Home => rsx! {
                for item in shop.read().items.iter().take(2) {
                    Card { key: "{item.id}", item: item.clone(), on_add: move |_| count += 1 }
                }
            },
            Page::Cart => rsx! {
                p { "{count} in the cart" }
            },
        }
        if menu() {
            div { class: "menu", role: "menu", "Settings" }
        }
    }
}

#[component]
fn Card(item: Item, on_add: EventHandler<()>) -> Element {
    let label = item.label();
    rsx! {
        article { "{label}",
            button { onclick: move |_| on_add.call(()), "Add {item.title}" }
        }
    }
}
"#;

#[test]
fn pages_menus_and_counters_work_like_in_the_app() {
    let dir = project(&[("src/main.rs", SHOP)]);
    let mut app = App::open(dir.path()).expect("an app");
    assert!(app.unclear.is_empty(), "{:?}", app.unclear);
    let home = page(&mut app);
    assert!(
        home.contains(r#"<button class="tab on" data-on-click="0">Home</button>"#),
        "{home}"
    );
    assert!(
        home.contains("<article>First example · 1000 IQD<button"),
        "{home}"
    );
    assert_eq!(home.matches("<article>").count(), 2);
    assert!(!home.contains("Settings"));

    tap(&mut app, "Add First example");
    tap(&mut app, "Add Second example");
    tap(&mut app, "More");
    tap(&mut app, "Cart");
    let cart = page(&mut app);
    assert!(cart.contains("<p>2 in the cart</p>"), "{cart}");
    assert!(
        cart.contains(r#"<div class="menu" role="menu">Settings</div>"#),
        "{cart}"
    );
    assert!(
        cart.contains(r#"<button class="tab on" data-on-click="1">Cart</button>"#),
        "{cart}"
    );
}

#[test]
fn a_change_of_the_code_shows_on_the_same_page() {
    let dir = project(&[
        ("src/main.rs", SHOP),
        ("assets/shop.css", ".menu { top: 0 }"),
    ]);
    let mut app = App::open(dir.path()).expect("an app");
    page(&mut app);
    tap(&mut app, "Cart");
    assert!(!app.refresh());
    let changed = SHOP.replace("in the cart", "things to pay");
    write(dir.path(), "src/main.rs", &changed);
    assert!(app.refresh());
    assert!(page(&mut app).contains("<p>0 things to pay</p>"));
    assert!(app.styles().contains(".menu { top: 0 }"));

    // A mistake is named, and the rest still stands.
    write(
        dir.path(),
        "src/main.rs",
        &changed.replace("let label = item.label();", "let label = ;"),
    );
    assert!(app.refresh());
    assert!(page(&mut app).contains("things to pay"));
    assert_eq!(app.unclear.len(), 1);
    assert!(
        app.unclear[0].why.starts_with("Card: "),
        "{:?}",
        app.unclear
    );
}

#[test]
fn knows_the_code_of_what_is_seen() {
    let dir = project(&[("src/main.rs", SHOP)]);
    let mut app = App::open(dir.path()).expect("an app");
    let shown = app.page();
    let places: Vec<String> = shown
        .split("data-src=\"")
        .skip(1)
        .filter_map(|part| part.split('"').next().map(str::to_owned))
        .collect();
    let code = app.code_of(&places);
    let names: Vec<&str> = code.iter().map(|piece| piece.name.as_str()).collect();
    assert_eq!(names, ["App", "Card"]);
    assert!(code[1].text.starts_with("fn Card(item: Item"));
    assert!(code[1].text.ends_with('}'));
}

#[test]
fn a_long_press_waits_and_a_tap_does_not() {
    let code = r#"
        #[component]
        fn App() -> Element {
            let mut held = use_signal(|| 0u64);
            let mut said = use_signal(|| "nothing".to_owned());
            rsx! {
                div {
                    onpointerdown: move |_| {
                        let id = held() + 1;
                        held.set(id);
                        spawn(async move {
                            TimeoutFuture::new(450).await;
                            if held() == id {
                                said.set("held".to_owned());
                            }
                        });
                    },
                    onpointerup: move |_| held.set(held() + 1),
                    "{said}"
                }
            }
        }
        fn main() { launch(App); }
    "#;
    let dir = project(&[("src/main.rs", code)]);
    let mut app = App::open(dir.path()).expect("an app");
    page(&mut app);
    app.set_time(1000);
    app.act(&[0], "");
    app.act(&[1], "");
    app.set_time(2000);
    assert!(page(&mut app).contains(">nothing<"));
    app.act(&[0], "");
    assert_eq!(app.next_due(), Some(2450));
    app.set_time(2450);
    assert!(page(&mut app).contains(">held<"));
}

#[test]
fn scripts_and_libraries_have_their_part() {
    let code = r#"
        #[wasm_bindgen]
        extern "C" {
            #[wasm_bindgen(js_namespace = ["my", "map"], js_name = drawTiles)]
            fn draw(place: &str, size: u32) -> String;
            #[wasm_bindgen(js_namespace = my)]
            fn show(on: bool);
        }
        #[component]
        fn App() -> Element {
            let mut count = use_signal(|| 2);
            let twice = use_memo(use_reactive!(|count| count() * 2));
            let mut page = String::new();
            pulldown_cmark::html::push_html(&mut page, Parser::new("**Hello** you"));
            rsx! {
                div { dangerous_inner_html: draw("the \"park\"", 9) }
                p { onclick: move |_| { count += 1; show(true); }, "{twice}" }
                div { dangerous_inner_html: "{page}" }
            }
        }
        fn main() { launch(App); }
    "#;
    let dir = project(&[("src/main.rs", code)]);
    let mut app = App::open(dir.path()).expect("an app");
    let shown = page(&mut app);
    let call = "\u{e000}my.map.drawTiles [\"the \\\"park\\\"\",9]\u{e001}";
    assert!(shown.contains(call), "{shown}");
    assert!(shown.contains(">4</p>"), "{shown}");
    assert!(shown.contains("<strong>Hello</strong> you"), "{shown}");
    assert!(app.calls().is_empty());
    app.act(&[0], "");
    assert!(page(&mut app).contains(">6</p>"));
    assert_eq!(app.calls(), ["my.show [true]"]);
}

#[test]
fn a_project_without_an_interface_is_no_app() {
    let dir = tempfile::tempdir().expect("folder");
    write(dir.path(), "Cargo.toml", "[package]\nname = \"tool\"\n");
    assert_eq!(App::open(dir.path()).err(), Some(NoApp::Unknown));
}
