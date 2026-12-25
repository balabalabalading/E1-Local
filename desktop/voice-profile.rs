// Both the runtime and microphone must agree. Use Cargo's profile family:
// turning on assertions or debug symbols in Release must not enable logging.
fn main() {
    println!("cargo::rerun-if-changed=../voice-profile.rs");
    println!("cargo::rustc-check-cfg=cfg(voice_logs)");
    // The private debug file writer uses Unix permissions and directory locks.
    // Windows diagnostics must work independently of this opt-in build feature.
    if std::env::var("PROFILE").as_deref() == Ok("debug")
        && std::env::var_os("CARGO_CFG_UNIX").is_some()
    {
        println!("cargo::rustc-cfg=voice_logs");
    }
}
