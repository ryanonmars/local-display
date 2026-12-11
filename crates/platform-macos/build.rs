fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let sources = [
        "native/accessibility.m",
        "native/cursor.m",
        "native/capture_probe.m",
        "native/display_topology.m",
        "native/virtual_display.m",
        "native/video_probe.m",
        "native/metal_probe.m",
        "native/stream.m",
        "native/permissions.m",
        "native/receiver_view.m",
    ];
    println!("cargo:rerun-if-changed=native/capture_settings.h");
    let mut build = cc::Build::new();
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
        "Metal",
        "QuartzCore",
        "ScreenCaptureKit",
        "VideoToolbox",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
