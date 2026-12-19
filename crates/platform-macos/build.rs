fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let sources = [
        "native/accessibility.m",
        "native/cursor.m",
        "native/input.m",
        "native/capture_probe.m",
        "native/display_topology.m",
        "native/virtual_display.m",
        "native/video_probe.m",
        "native/metal_probe.m",
        "native/network_path.m",
        "native/stream.m",
        "native/permissions.m",
        "native/receiver_view.m",
        "native/updater.m",
    ];
    println!("cargo:rerun-if-changed=native/capture_settings.h");
    println!("cargo:rerun-if-changed=native/capture_tag.h");
    let mut build = cc::Build::new();
    println!("cargo:rerun-if-env-changed=LOCAL_DISPLAY_SPARKLE_SDK");
    if let Some(sdk) = std::env::var_os("LOCAL_DISPLAY_SPARKLE_SDK") {
        let sdk = std::path::PathBuf::from(sdk);
        let headers = sdk.join("Sparkle.framework/Headers/SPUUpdater.h");
        assert!(
            headers.is_file(),
            "missing Sparkle SDK at {}",
            sdk.display()
        );
        println!("cargo:rerun-if-changed={}", headers.display());
        build
            .flag("-F")
            .flag(&sdk)
            .define("LD_SPARKLE_UPDATER", None);
    }
    println!("cargo:rerun-if-env-changed=LOCAL_DISPLAY_BUILD_ENCODER_TRIAL");
    if std::env::var("PROFILE").as_deref() == Ok("debug")
        && std::env::var("LOCAL_DISPLAY_BUILD_ENCODER_TRIAL").as_deref() == Ok("1")
    {
        println!("cargo:rerun-if-changed=native/encoder_trial.h");
        build.define("LD_ENCODER_TRIAL", None);
    }
    build
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .extra_warnings(true);
    for source in sources {
        println!("cargo:rerun-if-changed={source}");
        build.file(source);
    }
    build.compile("display_macos_probes");

    for framework in [
        "AppKit",
        "CoreFoundation",
        "CoreGraphics",
        "CoreMedia",
        "CoreVideo",
        "Foundation",
        "IOSurface",
        "Metal",
        "Network",
        "QuartzCore",
        "ScreenCaptureKit",
        "SystemConfiguration",
        "VideoToolbox",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
