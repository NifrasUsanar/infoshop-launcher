fn main() {
    // The UI files are embedded into the binary by Tauri. Rebuild whenever one
    // of them changes, so a release build never ships an older setup window.
    println!("cargo:rerun-if-changed=ui/index.html");
    println!("cargo:rerun-if-changed=ui/setup.html");
    println!("cargo:rerun-if-changed=ui/logo.png");

    tauri_build::build()
}
