//! Builds the icon and the name shown in Explorer and Task Manager into the Windows .exe.
//!
//! This needs Microsoft's resource compiler, so it only runs when building on Windows (as
//! the GitHub workflows do). Checking the Windows build from a Mac skips it.

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/icon.ico");

    let target_is_windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    // `cfg!(windows)` is about the machine running this script, which is the one building.
    if target_is_windows && cfg!(windows) {
        winresource::WindowsResource::new()
            .set_icon("../../assets/icon.ico")
            .set("ProductName", "Headshot Studio")
            .set("FileDescription", "Headshot Studio")
            .set(
                "LegalCopyright",
                "Copyright (c) 2026 sf-steve. MIT licence.",
            )
            .compile()?;
    }
    Ok(())
}
