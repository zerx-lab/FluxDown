// Modified by Longbridge for gpui-fast.
#![allow(clippy::disallowed_methods, reason = "build scripts are exempt")]

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    // fast: windows-manifest-provided-by-host skips it for a host that embeds the manifest itself.

    #[cfg(all(
        feature = "windows-manifest",
        not(feature = "windows-manifest-provided-by-host")
    ))]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo::rerun-if-changed=resources/gpui.manifest.xml");
        println!("cargo::rerun-if-changed=resources/gpui.rc");
        embed_resource::compile(
            "resources/gpui.rc",
            embed_resource::ParamsIncludeDirs(["resources"]),
        )
        .manifest_required()
        .unwrap();
    }
}
