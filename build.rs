fn main() {
    #[cfg(target_os = "windows")]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/shotrust.ico");
        res.set("ProductName", "ShotRust");
        res.set("FileDescription", "ShotRust - Fast Windows screenshot & annotation");
        if let Err(err) = res.compile() {
            println!("cargo:warning=winres failed: {err}");
        }
    }
}
