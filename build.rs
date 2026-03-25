fn main() {
    slint_build::compile("ui/appwindow.slint").unwrap();

    #[cfg(windows)]
    {
        // 告诉 Cargo 当 icon.ico 改变时重新运行 build.rs
        println!("cargo:rerun-if-changed=icon.ico");

        // 获取项目根目录的绝对路径
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let icon_path = std::path::Path::new(&manifest_dir).join("icon.ico");

        let mut res = winres::WindowsResource::new();
        res.set_icon(icon_path.to_str().unwrap());
        res.compile().unwrap();
    }
}
