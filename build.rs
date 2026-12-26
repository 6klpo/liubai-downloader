// Windows 版嵌入图标（assets/icon.ico）；其他平台什么都不做。
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") { return; }
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let out = std::env::var("OUT_DIR").unwrap();
    let rc = format!("{out}/icon.rc");
    std::fs::write(&rc, format!("1 ICON \"{dir}/assets/icon.ico\"\n")).unwrap();
    let obj = format!("{out}/icon.o");
    // 优先用环境变量 WINDRES，其次 PATH 里的 x86_64-w64-mingw32-windres
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let ok = std::process::Command::new(&windres).args([&rc, "-O", "coff", "-o", &obj]).status()
        .map(|s| s.success()).unwrap_or(false);
    if ok { println!("cargo:rustc-link-arg={obj}"); }
    else { println!("cargo:warning=windres 不可用，exe 将没有图标"); }
}
