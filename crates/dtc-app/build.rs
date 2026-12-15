fn main() {
    println!("cargo:rerun-if-changed=app_icon.ico");

    let mut res = winresource::WindowsResource::new();
    res.set_icon("app_icon.ico");
    res.compile().expect("嵌入应用图标失败");
}
