fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let source = "src/macos/window_stream.m";
    println!("cargo:rerun-if-changed={source}");
    // Match rustc's target instead of cc's SDK-version default. This keeps
    // ScreenCaptureKit weak-linked on deployments predating the framework.
    let rustc = std::env::var_os("RUSTC").expect("Cargo sets RUSTC");
    let target = std::env::var("TARGET").expect("Cargo sets TARGET");
    let version = std::process::Command::new(rustc)
        .args(["--target", &target, "--print", "deployment-target"])
        .output()
        .expect("query rustc macOS deployment target");
    let deployment = std::str::from_utf8(&version.stdout)
        .unwrap()
        .trim()
        .strip_prefix("MACOSX_DEPLOYMENT_TARGET=")
        .expect("rustc macOS deployment target");
    cc::Build::new()
        .env("MACOSX_DEPLOYMENT_TARGET", deployment)
        .file(source)
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .compile("wb_window_stream");
    for framework in ["ScreenCaptureKit", "CoreMedia", "CoreVideo", "AppKit"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
