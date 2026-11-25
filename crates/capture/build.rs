//! ScreenCaptureKit's Swift bridge loads `@rpath/libswift_Concurrency.dylib`.
//! macOS ships that runtime under `/usr/lib/swift` (often via the dyld cache).

fn main() {
    #[cfg(target_os = "macos")]
    {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}
