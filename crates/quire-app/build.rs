fn main() {
    println!("cargo:rerun-if-changed=assets/quire.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/quire.ico");
        res.set("ProductName", "Quire");
        res.set("FileDescription", "Quire PDF Viewer");
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows icon resource: {err}");
        }
    }
}
