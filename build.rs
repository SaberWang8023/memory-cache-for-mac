fn main() {
    println!("cargo:rerun-if-changed=src/system/apfs.c");
    cc::Build::new()
        .file("src/system/apfs.c")
        .compile("ramdisk_apfs");
}
