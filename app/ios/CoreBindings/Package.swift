// swift-tools-version: 6.2
// CoreBindings：Rust 核心（crate `fluxdown_mobile`）的 Swift 绑定，由 UniFFI 生成。
// `Artifacts/` 与 `Sources/` 都是 `../scripts/build-core.sh` 的产物，不入库；改了 `native/` 后重跑它。
import PackageDescription

let package = Package(
    name: "CoreBindings",
    platforms: [.iOS("26.1")],
    products: [
        .library(name: "CoreBindings", targets: ["CoreBindings"]),
    ],
    targets: [
        .binaryTarget(
            name: "fluxdown_mobileFFI",
            path: "Artifacts/fluxdown_mobileFFI.xcframework"
        ),
        .target(
            name: "CoreBindings",
            dependencies: ["fluxdown_mobileFFI"],
            // UniFFI 生成的代码按 Swift 5 语言模式编译（其并发注解不满足 Swift 6 严格检查）。
            swiftSettings: [.swiftLanguageMode(.v5)],
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("CoreFoundation"),
                .linkedLibrary("resolv"),
            ]
        ),
    ]
)
