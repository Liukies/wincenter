fn main() {
    winresource::WindowsResource::new()
        .set_icon("../wincenter.ico")
        .compile_for("WinCenter-CPUI")
        .expect("无法嵌入 WinCenter 程序图标");
    println!("cargo:rerun-if-changed=../wincenter.ico");
}
