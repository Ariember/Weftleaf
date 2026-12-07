//! Host-side UniFFI bindings generator entry point used by `WeftLeaf_android/scripts/build-rust-core.ps1`.

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn main() {
    uniffi::uniffi_bindgen_main();
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn main() {
    panic!("uniffi-bindgen is a host-only build tool and cannot run on mobile targets");
}
