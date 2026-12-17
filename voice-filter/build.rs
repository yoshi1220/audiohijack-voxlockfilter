fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
        && std::env::var_os("CARGO_FEATURE_AU").is_some()
    {
        // ld otherwise embeds the absolute build directory as LC_ID_DYLIB.
        // Set the ID before Truce signs the bundle.
        println!("cargo::rustc-cdylib-link-arg=-Wl,-install_name,@rpath/VoiceFilterGainTest");
    }
}
