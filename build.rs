fn main() {
    slint_build::compile("ui/appwindow.slint").unwrap();

    #[cfg(windows)]
    {
        // 告诉 Cargo 当 icon.ico 改变时重新运行 build.rs
        println!("cargo:rerun-if-changed=icon.ico");

        let mut res = winres::WindowsResource::new();
        res.set_icon("icon.ico");
        res.compile().unwrap();
    }
}
