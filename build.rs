fn main() {
    #[cfg(feature = "experimental-bzip3")]
    pkg_config::Config::new()
        .atleast_version("1.5.5")
        .statik(false)
        .probe("bzip3")
        .expect("experimental-bzip3 requires shared libbzip3 >= 1.5.5 and its bzip3.pc file");

    println!("cargo:rerun-if-changed=src/tarcli/regex_subexpressions.c");
    println!("cargo:rerun-if-changed=src/tarcli/locale_character.c");
    println!("cargo:rerun-if-changed=src/tarcli/tape_device.c");
    cc::Build::new()
        .file("src/tarcli/regex_subexpressions.c")
        .file("src/tarcli/locale_character.c")
        .file("src/tarcli/tape_device.c")
        .compile("xc_system_shims");
}
