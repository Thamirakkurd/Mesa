#[allow(dead_code)]
#[path = "../../../../crates/mesa-runtime/src/site/find.rs"]
mod find;
fn main() {
    let site = find::Site::find(std::env::args().nth(1).unwrap().as_ref()).expect("no site");
    println!("export FOLDER='{}'", site.folder);
    for (name, value) in site.way.settings() { println!("export {name}='{value}'"); }
}
