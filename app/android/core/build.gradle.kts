plugins {
    alias(libs.plugins.android.library)
}

// :core —— 不碰 Android API 的纯逻辑：JSON、桥接错误与参数、主机快照镜像、通知选择、intent 解析、导出状态机。
// 全部由 JVM 单测覆盖。
android {
    namespace = "com.fluxdown.core"
    compileSdk {
        version = release(37)
    }

    defaultConfig {
        minSdk = 26
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

// 三端共用的用例在模块之外；登记为输入，改了用例才会重跑。
tasks.withType<Test>().configureEach {
    inputs.file(rootProject.file("../src/features/newtask/__tests__/text-links.json"))
        .withPropertyName("textLinkCases")
        .withPathSensitivity(PathSensitivity.NONE)
}

// 失败归类的用例与界面、iOS 共用一份；它变了也要重跑单测。
val failureCases = rootProject.layout.projectDirectory.file("../src/features/task/__tests__/failure-cases.json")

tasks.withType<Test>().configureEach {
    inputs.file(failureCases).withPropertyName("failureCases").withPathSensitivity(PathSensitivity.NONE)
    systemProperty("fluxdown.failureCases", failureCases.asFile.path)
}

dependencies {
    api(libs.kotlinx.coroutines.core)
    testImplementation(libs.junit)
    testImplementation(libs.kotlinx.coroutines.test)
}
