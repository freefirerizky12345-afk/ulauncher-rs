fn main() {
    // zlib backs `untar` (gzopen/gzread) and `libm` backs the calc mode.
    // Both are always present on a Linux desktop; declare them here instead of
    // pulling a decompression crate into the dependency tree.
    println!("cargo:rustc-link-lib=z");
    println!("cargo:rustc-link-lib=m");
}
