// Embed the Fe icon + version info into ferrum.exe itself, so Explorer, the
// taskbar and Task Manager show the Ferrum icon/name for the exe file too
// (the runtime window icon is set separately in main.rs).
fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("icon.ico");
        res.set("FileDescription", "Ferrum");
        res.set("ProductName", "Ferrum");
        res.set("FileVersion", "0.3.5");
        res.set("ProductVersion", "0.3.5");
        res.set("OriginalFilename", "ferrum.exe");
        res.set("LegalCopyright", "Ferrum");
        // Only brand ferrum.exe — helper binaries in src/bin (wv2patch) stay plain.
        if let Err(e) = res.compile_for("ferrum") {
            println!("cargo:warning=winresource failed: {e}");
        }
    }
    println!("cargo:rerun-if-changed=icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
}
