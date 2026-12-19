// Both the runtime and microphone must agree. Use Cargo's profile family:
// turning on assertions or debug symbols in Release must not enable logging.
fn main() {
    println!("cargo::rerun-if-changed=../voice-profile.rs");
    println!("cargo::rustc-check-cfg=cfg(voice_logs)");
    if std::env::var("PROFILE").as_deref() == Ok("debug") {
        println!("cargo::rustc-cfg=voice_logs");
    }
}
