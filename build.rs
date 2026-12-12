#[cfg(windows)]
fn main() {
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/betterwinrar.ico");
    res.set("ProductName", "BetterWinRAR");
    res.set("FileDescription", "BetterWinRAR - free archive manager");
    res.set("LegalCopyright", "BetterWinRAR contributors");
    if let Err(e) = res.compile() {
        println!("cargo:warning=failed to embed Windows resource: {e}");
    }
    println!("cargo:rerun-if-changed=assets/betterwinrar.ico");
}

#[cfg(not(windows))]
fn main() {}
