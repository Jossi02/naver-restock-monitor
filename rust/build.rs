fn main() {
    #[cfg(feature = "desktop")]
    {
        println!("cargo:rerun-if-changed=ui");
        tauri_build::build()
    }
}
