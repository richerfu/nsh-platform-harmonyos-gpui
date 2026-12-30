//! Link the N-API bridge when building the device library.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("ohos") {
        napi_build_ohos::setup();
        // khronos-egl uses static bindings without pkg-config on OHOS.
        // The dynamic loader resolves the fallback even on Vulkan devices.
        if std::env::var_os("CARGO_FEATURE_GPU").is_some() {
            println!("cargo:rustc-link-lib=EGL");
        }
        println!("cargo:rustc-link-lib=dylib=c++_shared");
    }
}
