// 模块：:core（纯逻辑，JVM 单测）→ :bridge（UniFFI native/mobile 适配）→ :app（NshView 外壳与系统能力）
plugins {
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.android.library) apply false
    // 只为把 AGP 内建 Kotlin 使用的 KGP 固定到 libs.versions.toml 的版本；各模块不应用它（AGP 9 内建 Kotlin）。
    alias(libs.plugins.kotlin.android) apply false
}
