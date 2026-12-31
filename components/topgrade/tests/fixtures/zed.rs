//! Offline native stand-in for both files in the Linux bundle.
use std::{env, fs};

fn main() {
    assert_eq!(env::args().skip(1).collect::<Vec<_>>(), ["--version"]);
    let exe = env::current_exe().unwrap();
    let app = exe.parent().unwrap().parent().unwrap();
    let versions = fs::read_to_string(app.join("versions")).unwrap();
    let live = app.parent().unwrap().ends_with(".local");
    let version = versions.split_whitespace().nth(usize::from(live)).unwrap();
    let editor = if version == "1.2.9" {
        app.join("stale")
    } else {
        app.join("libexec/zed-editor")
    };
    let channel = if app.ends_with("zed-preview.app") {
        "preview "
    } else {
        ""
    };
    println!("Zed {channel}{version} abcdef0  – {}", editor.display());
}
