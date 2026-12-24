#[allow(dead_code)]
#[path = "../../../../crates/mesa-runtime/src/site/find.rs"]
mod find;
fn main() {
    let root = std::env::args().nth(1).unwrap();
    let site = find::Site::find(root.as_ref()).expect("no site");
    println!("export NODE_IS={}", site.node(root.as_ref()));
    println!("export FOLDER='{}'", site.folder);
    for (name, value) in site.way.settings() { println!("export {name}='{value}'"); }
}
