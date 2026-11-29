fn main() {
    // gpui_platform owns MANIFEST#1. The packaging workflow adds the application identity.
    println!("cargo:rerun-if-changed=build.rs");
}
