// Only these are called from a page (the launcher, for the back key); the
// rest are the app's own, called from Rust, which no permission gates.
const COMMANDS: &[&str] = &["register_listener", "remove_listener"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .ios_path("ios")
        .build();
}
