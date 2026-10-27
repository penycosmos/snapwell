use std::{env, fs, path::PathBuf, process::Command};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = "extension/schemas/org.snapwell.Snapwell.gschema.xml";
    println!("cargo:rerun-if-changed={source}");
    let output = PathBuf::from(env::var_os("OUT_DIR").ok_or("Cargo did not provide OUT_DIR")?);
    fs::copy(source, output.join("org.snapwell.Snapwell.gschema.xml"))?;
    let result = Command::new("glib-compile-schemas")
        .arg("--strict")
        .arg(&output)
        .status()?;
    if !result.success() {
        return Err("application settings schema did not compile".into());
    }
    println!(
        "cargo:rustc-env=SNAPWELL_BUILT_SCHEMA_DIR={}",
        output.display()
    );
    Ok(())
}
