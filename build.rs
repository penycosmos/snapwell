use std::{env, fs, path::PathBuf, process::Command};
fn main() {
    let source = "extension/schemas/org.snapwell.Snapwell.gschema.xml";
    println!("cargo:rerun-if-changed={source}");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));
    fs::copy(source, output.join("org.snapwell.Snapwell.gschema.xml"))
        .expect("copy application settings schema");
    let result = Command::new("glib-compile-schemas")
        .arg("--strict")
        .arg(&output)
        .status()
        .expect("glib-compile-schemas must be installed");
    assert!(result.success(), "application settings schema must compile");
    println!(
        "cargo:rustc-env=SNAPWELL_BUILT_SCHEMA_DIR={}",
        output.display()
    );
}
