fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let sources = [
        "native/virtual_display.m",
        "native/video_probe.m",
        "native/metal_probe.m",
    ];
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
        "CoreGraphics",
        "CoreMedia",
        "CoreVideo",
        "Foundation",
        "Metal",
        "VideoToolbox",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
