fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .set("ProductName", "VLC Watch Party")
        .set("FileDescription", "VLC Watch Party")
        .compile()
        .expect("the Windows SDK resource compiler is needed");
}
