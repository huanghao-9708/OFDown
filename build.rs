fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=ui/ofdown.ico");
    winresource::WindowsResource::new()
        .set_icon("ui/ofdown.ico")
        .set("FileDescription", "OFDown")
        .set("ProductName", "OFDown")
        .compile()
        .expect("Windows SDK resource compiler is required");
}
