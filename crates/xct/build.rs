fn main() {
    println!("cargo:rerun-if-changed=src/regex_subexpressions.c");
    println!("cargo:rerun-if-changed=src/locale_character.c");
    println!("cargo:rerun-if-changed=src/tape_device.c");
    let mut shims = cc::Build::new();
    shims
        .file("src/regex_subexpressions.c")
        .file("src/locale_character.c")
        .file("src/tape_device.c");
    if std::env::var_os("CARGO_FEATURE_TAPE").is_none() {
        // Every file then reports that it is not a tape device.
        shims.define("XC_NO_TAPE", None);
    }
    shims.compile("xc_system_shims");
}
