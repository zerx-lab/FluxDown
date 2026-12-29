// swift-tools-version: 6.2
// ShellKit：iOS 外壳里不碰系统界面、也不碰 Rust 核心的逻辑（状态归约、通知与续跑计算、唤起解析、错误编码、名册）。
// 单独成包：不依赖 Rust 产物与模拟器，`swift test --package-path app/ios/ShellKit` 直接在 macOS 上跑。
import PackageDescription

let package = Package(
    name: "ShellKit",
    platforms: [.iOS("26.1"), .macOS(.v26)],
    products: [
        .library(name: "ShellKit", targets: ["ShellKit"]),
    ],
    targets: [
        .target(name: "ShellKit"),
        // `PluginPackage.swift` 只编入应用的完整版，这里是指向它的链接：不进商店版，单测照样在 macOS 上跑。
        .testTarget(name: "ShellKitTests", dependencies: ["ShellKit"], swiftSettings: [.define("FULL_FLAVOR")]),
    ]
)
