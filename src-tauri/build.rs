fn main() {
    assert_eq!(
        std::env::var("CARGO_CFG_TARGET_OS").as_deref(),
        Ok("windows"),
        "Stremiro only supports Windows"
    );

    println!("cargo:rerun-if-changed=icons");

    let lib_dir = std::path::Path::new("lib");
    println!("cargo:rerun-if-changed={}", lib_dir.display());
    let mut dll_names: Vec<_> = std::fs::read_dir(lib_dir)
        .expect("Failed to read lib directory")
        .map(|entry| entry.expect("Failed to read lib directory entry"))
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "dll"))
        .map(|entry| entry.file_name())
        .collect();
    dll_names.sort();
    assert!(
        dll_names == ["libmpv-2.dll", "libmpv-wrapper.dll"],
        "Expected exactly one libmpv-2.dll plus one libmpv-wrapper.dll in lib, found: {dll_names:?}"
    );

    tauri_build::build()
}
