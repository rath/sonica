fn main() {
    println!("cargo:rerun-if-changed=src/encode/avwriter.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    cc::Build::new()
        .file("src/encode/avwriter.m")
        .flag("-fobjc-arc")
        .flag("-fobjc-arc-exceptions")
        .flag("-fblocks")
        .compile("sonica_avwriter");

    for framework in [
        "AVFoundation",
        "CoreFoundation",
        "CoreMedia",
        "CoreVideo",
        "Foundation",
        "Metal",
        "VideoToolbox",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    println!("cargo:rustc-link-lib=objc");
}
