use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets");
    let target = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo must set OUT_DIR"))
        .join("rail.gresource");
    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir=assets")
        .arg("--target")
        .arg(&target)
        .arg("assets/rail.gresource.xml")
        .status()
        .expect("run glib-compile-resources to embed Rail's icons");
    assert!(status.success(), "compile Rail's icon resources");
}
