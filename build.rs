fn main() {
    println!(
        "cargo:rustc-env=ORD_BUILD_TARGET={}",
        std::env::var("TARGET").unwrap()
    );
}
