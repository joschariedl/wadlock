fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winres::WindowsResource::new();
    res.set_language(0x0409)
        .set("CompanyName", "Joscha Riedl")
        .set("ProductName", "WADlock")
        .set(
            "FileDescription",
            "WADlock - game library and launcher for UZDoom",
        )
        .set("OriginalFilename", "wadlock.exe")
        .set("InternalName", "wadlock")
        .set("LegalCopyright", "Copyright (c) 2026 WADlock contributors");
    res.compile()
        .expect("failed to compile Windows VERSIONINFO resource");
}
