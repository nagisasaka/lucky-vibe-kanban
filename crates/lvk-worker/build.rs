fn main() {
    // Debian musl-gcc specs inject a loader even for Rust's static PIE.
    if std::env::var("TARGET").as_deref() == Ok("x86_64-unknown-linux-musl") {
        println!("cargo:rustc-link-arg-bin=lvk-worker=-Wl,--no-dynamic-linker");
    }
}
