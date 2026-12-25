fn main() {
    println!("cargo:rerun-if-changed=res");
    embed_resource::compile("res/app.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
    // Эти библиотеки нужны редко: Windows загрузит их только при первом обращении.
    for dll in [
        "mfplat.dll",
        "mfreadwrite.dll",
        "d3d11.dll",
        "dxgi.dll",
        "winhttp.dll",
        "comdlg32.dll",
        "elscore.dll",
    ] {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
}
