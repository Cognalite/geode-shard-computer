fn main() {
    println!("cargo:rerun-if-changed=geode-computer-host.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("geode-computer-host.manifest");
        println!("cargo:rustc-link-arg-bin=geode-computer-host=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=geode-computer-host=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}
