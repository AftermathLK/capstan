fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/capstan.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/capstan.ico");
        res.set("ProductName", "Capstan");
        res.set("FileDescription", "Capstan Native Desktop Screen Recorder");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Failed to embed Windows icon resource: {e}");
        }
    }
}
