fn main() {
    #[cfg(feature = "experimental-bzip3")]
    pkg_config::Config::new()
        .atleast_version("1.5.5")
        .statik(false)
        .probe("bzip3")
        .expect("experimental-bzip3 requires shared libbzip3 >= 1.5.5 and its bzip3.pc file");
}
