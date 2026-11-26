fn main() {
    // `scripts/build.py` invokes cargo directly. Track the UI and icon sources so
    // every packaged binary embeds the current frontend, without a Tauri watcher.
    println!("cargo:rerun-if-changed=../ui");
    println!("cargo:rerun-if-changed=icons");
    println!("cargo:rerun-if-changed=Info.plist");
    tauri_build::build()
}
