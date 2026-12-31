import groovy.json.JsonSlurper
import javax.inject.Inject

plugins {
    alias(libs.plugins.android.application)
}

/**
 * 原生文案（通知、磁贴、系统对话框）与 TSX 界面用同一份词典：`app/scripts/sync-i18n.ts` 合并出的 `app/assets/i18n/<语言>.json`。
 * 只生成 Kotlin 与 XML 引用到的键；完整词典随界面包走，不在 resources.arsc 里再放一份。
 * 构建期为目录下每个语言文件生成资源：en → 默认 `values`；繁中（zh-TW / zh-HK / zh-MO / zh-Hant*）→ `b+zh+Hant`
 * （Hant script 覆盖 TW / HK / MO，不按地域复制翻译）；其余按 BCP 47 生成（tr → `values-tr`，pt-BR → `values-b+pt+BR`）。
 * 新增语言只需新增 JSON，`localeFilters` 同样自动跟随。与英文相同（含尚未翻译）的值不写出，由 Android 资源回退到英文。
 * 占位符 `{name}` 原样保留，由 `fill()` 运行期替换。禁止在 res/ 里手写同名文案。
 */
/** 词典语言代码（JSON 文件名）↔ Android 资源限定符，资源生成与 localeFilters 共用。 */
object I18nLocales {
    /** 英文为默认资源返回 null。 */
    fun qualifier(code: String): String? {
        val parts = code.split('-', '_')
        val lang = parts[0].lowercase()
        val rest = parts.drop(1)
        return when {
            lang == "en" && rest.isEmpty() -> null
            lang == "zh" && rest.firstOrNull()?.lowercase() in setOf("tw", "hk", "mo", "hant") -> "b+zh+Hant"
            rest.isEmpty() -> lang
            else -> (listOf("b", lang) + rest).joinToString("+")
        }
    }

    /** `localeFilters` / localeConfig 用的语言标识。 */
    fun localeFilter(code: String): String = qualifier(code) ?: "en"

    fun locales(dir: File): List<String> =
        dir.listFiles { f -> f.isFile && f.name.endsWith(".json") }.orEmpty().map { it.nameWithoutExtension }.sorted()
}

abstract class GenerateI18nResources : DefaultTask() {
    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val i18nDir: DirectoryProperty

    /** 引用文案的 Kotlin 源码、清单与资源 XML。 */
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val usages: ConfigurableFileCollection

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun generate() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        val reference = Regex("""(?:R\.string\.|@string/)(\w+)""")
        val keys = usages.files.flatMapTo(sortedSetOf<String>()) { file ->
            reference.findAll(file.readText()).map { it.groupValues[1] }.toList()
        }
        val english = table("en")
        for (lang in I18nLocales.locales(i18nDir.get().asFile)) {
            val qualifier = I18nLocales.qualifier(lang)
            val table = if (qualifier == null) english else table(lang)
            val xml = buildString {
                append("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<resources>\n")
                for (key in keys) {
                    // 词典里没有的是 res/ 自己的字符串（app_name）；真正写错的键由编译报出。
                    val value = table[key] as? String ?: continue
                    if (qualifier != null && (value.isEmpty() || value == english[key])) continue
                    append("    <string name=\"").append(key).append("\" formatted=\"false\">")
                        .append(escape(value)).append("</string>\n")
                }
                append("</resources>\n")
            }
            File(out, qualifier?.let { "values-$it" } ?: "values").apply { mkdirs() }
                .resolve("strings_i18n.xml").writeText(xml)
        }
    }

    private fun table(lang: String): Map<*, *> =
        JsonSlurper().parse(i18nDir.file("$lang.json").get().asFile) as Map<*, *>

    private fun escape(s: String): String {
        val b = StringBuilder(s.length + 8)
        s.forEachIndexed { i, c ->
            when (c) {
                '&' -> b.append("&amp;")
                '<' -> b.append("&lt;")
                '>' -> b.append("&gt;")
                '\\' -> b.append("\\\\")
                '\'' -> b.append("\\'")
                '"' -> b.append("\\\"")
                '\n' -> b.append("\\n")
                '\t' -> b.append("\\t")
                '@', '?' -> if (i == 0) b.append('\\').append(c) else b.append(c)
                else -> b.append(c)
            }
        }
        return b.toString()
    }
}

/** 本机工具定位：IDE 启动的 Gradle 守护进程 PATH 常不含 bun / nsh 的安装目录。 */
object UiTools {
    private fun dirs(explicit: String?): List<String> {
        val home = System.getProperty("user.home")
        return listOfNotNull(
            explicit?.takeIf { it.isNotBlank() },
            System.getenv("BUN_INSTALL")?.takeIf { it.isNotBlank() }?.let { "$it/bin" },
            "$home/.bun/bin",
            "$home/.local/bin",
            "/opt/homebrew/bin",
            "/usr/local/bin",
        ).filter { File(it).isDirectory }
    }

    fun path(explicit: String?): String =
        (dirs(explicit) + listOfNotNull(System.getenv("PATH"))).joinToString(File.pathSeparator)

    fun bun(explicit: String?): String {
        val names = listOf("bun", "bun.exe")
        return path(explicit).split(File.pathSeparator)
            .flatMap { dir -> names.map { File(dir, it) } }
            .firstOrNull { it.isFile }?.absolutePath
            ?: throw GradleException("未找到 bun：安装 bun，或用 Gradle 属性 fluxdown.bunBin 指定它所在目录")
    }
}

/** 由仓库 `assets/i18n` 生成界面词典（`app/scripts/sync-i18n.ts`），写到 `app/assets/i18n`。 */
abstract class SyncI18n @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:Internal
    abstract val repoRoot: DirectoryProperty

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Input
    @get:Optional
    abstract val bunBin: Property<String>

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun sync() {
        exec.exec {
            workingDir = repoRoot.get().asFile
            environment("PATH", UiTools.path(bunBin.orNull))
            commandLine(UiTools.bun(bunBin.orNull), "app/scripts/sync-i18n.ts")
        }
    }
}

/** 下载并校验 NSH 嵌入 SDK（`app/scripts/fetch-sdk.ts`）；两个 AAR 都在时不联网。 */
abstract class FetchNshSdk @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:Internal
    abstract val repoRoot: DirectoryProperty

    @get:InputFile
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val script: RegularFileProperty

    @get:Input
    @get:Optional
    abstract val bunBin: Property<String>

    @get:OutputFiles
    abstract val aars: ConfigurableFileCollection

    @TaskAction
    fun fetch() {
        exec.exec {
            workingDir = repoRoot.get().asFile
            environment("PATH", UiTools.path(bunBin.orNull))
            commandLine(UiTools.bun(bunBin.orNull), script.get().asFile.absolutePath, "android")
        }
        aars.forEach { check(it.isFile) { "fetch-sdk.ts 未产出 $it" } }
    }
}

/**
 * 调 `app/scripts/build-ui.ts`（`nsh build --release`）产出界面包，作为 APK 的 `assets/nsh/`；
 * 内置浏览器的网页脚本与插件页面脚本的运行时放在 `assets/browser/`。
 */
abstract class BuildNshUi @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:Internal
    abstract val repoRoot: DirectoryProperty

    /** TSX、共享协议类型、文案与构建脚本：任一变化即重建。 */
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Input
    @get:Optional
    abstract val bunBin: Property<String>

    /** assets 源目录；界面包在其 `nsh/` 下（`NshView.loadAssetBundle("nsh")`）。 */
    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun build() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        val target = File(out, "nsh").apply { mkdirs() }
        exec.exec {
            workingDir = repoRoot.get().asFile
            environment("PATH", UiTools.path(bunBin.orNull))
            commandLine(UiTools.bun(bunBin.orNull), "app/scripts/build-ui.ts", "--flavor", "full", "--out", target.absolutePath)
        }
        check(File(target, "bundle.nshc").isFile) { "build-ui.ts 未产出 nsh/bundle.nshc" }
        // 内置浏览器注入网页的脚本：嗅探脚本取自扩展的嗅探钩子，另有插件页面脚本的运行时。
        exec.exec {
            workingDir = repoRoot.get().asFile
            environment("PATH", UiTools.path(bunBin.orNull))
            commandLine(
                UiTools.bun(bunBin.orNull), "app/scripts/build-sniffer.ts",
                "--out", File(out, "browser/sniffer.js").absolutePath,
                "--page-script", File(out, "browser/page-script.js").absolutePath,
            )
        }
    }
}

private val repo = rootProject.layout.projectDirectory.dir("../..")
private val bunBinProperty = providers.gradleProperty("fluxdown.bunBin")
private val nshSdk = repo.dir("app/.sdk/android")

/**
 * 界面热重载（仅 debug）：`-Pfluxdown.nshDevServer=ws://127.0.0.1:8790/ws` 时改用 nsh-dev.aar 并连接 `nsh dev`，
 * 配合 `adb reverse tcp:8790 tcp:8790`。缺省时 debug 与 release 用同一份运行时和同一份界面包。
 */
private val nshDevServer: String = providers.gradleProperty("fluxdown.nshDevServer").orElse("").get()

val syncI18n = tasks.register<SyncI18n>("syncI18n") {
    description = "生成界面词典 app/assets/i18n"
    repoRoot.set(repo)
    bunBin.set(bunBinProperty)
    sources.from(
        fileTree(repo) {
            include("assets/i18n/*.json", "app/nsh.json", "app/scripts/sync-i18n.ts")
        },
    )
    outputDir.set(repo.dir("app/assets/i18n"))
}

val generateI18n = tasks.register<GenerateI18nResources>("generateI18nResources") {
    description = "生成原生代码用到的文案资源"
    i18nDir.set(syncI18n.flatMap { it.outputDir })
    usages.from(
        fileTree("src/main") {
            include("AndroidManifest.xml", "java/**/*.kt", "res/**/*.xml")
        },
    )
    outputDir.set(layout.buildDirectory.dir("generated/i18n/res"))
}

val fetchNshSdk = tasks.register<FetchNshSdk>("fetchNshSdk") {
    description = "下载并校验 NSH 嵌入 SDK 到 app/.sdk"
    repoRoot.set(repo)
    script.set(repo.file("app/scripts/fetch-sdk.ts"))
    bunBin.set(bunBinProperty)
    aars.from(nshSdk.file("nsh.aar"), nshSdk.file("nsh-dev.aar"))
}

val buildNshUi = tasks.register<BuildNshUi>("buildNshUi") {
    description = "构建 NSH 界面包（nsh build --release）"
    // build-ui.ts 自己也会生成词典；先跑完，免得两处同时写 app/assets/i18n。
    dependsOn(syncI18n)
    repoRoot.set(repo)
    bunBin.set(bunBinProperty)
    sources.from(
        fileTree(repo) {
            include("app/*.tsx", "app/*.json", "app/src/**", "app/assets/**", "app/scripts/**")
            include("web/src/**/*.ts", "web/src/**/*.json", "assets/i18n/*.json", "assets/icon-packs/**")
            include("fluxDown/page/*.ts", "fluxDown/rules/*", "fluxDown/utils/*.ts", "fluxDown/background/page-scripts/*.ts")
            // 随包的插件界面运行时（`assets/nsh/plugins/`）。
            include("packages/plugin-ui/*.tsx", "packages/plugin-ui/nsh.json", "packages/plugin-ui/src/**")
            include("packages/plugin-ui/scripts/build-runtime.ts")
            // 生成的词典与测试不参与输入。
            exclude("app/assets/i18n/**", "app/src/i18n/tables.gen.ts", "**/*.test.ts", "**/*.test.tsx")
        },
    )
    outputDir.set(layout.buildDirectory.dir("generated/nsh/assets"))
}

androidComponents {
    onVariants { variant ->
        variant.sources.res?.addGeneratedSourceDirectory(generateI18n, GenerateI18nResources::outputDir)
        variant.sources.assets?.addGeneratedSourceDirectory(buildNshUi, BuildNshUi::outputDir)
    }
}

/**
 * 发布参数（均可选；`scripts/package.sh` 与 CI 经此注入，本地开发构建无需设置）：
 *  - Gradle 属性 `fluxdown.version`：versionName（可带 `-rc.1` 之类后缀）；versionCode 由前三段派生
 *    `MAJ*1000000 + MIN*10000 + PAT*100`，与历代 Android 版同一公式，同一 applicationId 覆盖安装时单调递增；
 *  - 环境变量 `FLUXDOWN_ANDROID_KEYSTORE`（.jks 路径）/ `FLUXDOWN_ANDROID_KEYSTORE_PASSWORD` /
 *    `FLUXDOWN_ANDROID_KEY_ALIAS` / `FLUXDOWN_ANDROID_KEY_PASSWORD`：齐全时 release 用该密钥签名；全缺则 release 不签名；
 *    只给一部分直接失败，避免静默产出未签名包；
 *  - Gradle 属性 `fluxdown.splitAbi=true`：在 universal 包之外再按 ABI 拆出单 ABI 包。
 */
object Release {
    private val VERSION = Regex("""^(\d+)\.(\d+)\.(\d+)(?:-[0-9A-Za-z.]+)?$""")

    fun versionCode(versionName: String): Int {
        val match = VERSION.matchEntire(versionName)
            ?: throw GradleException("fluxdown.version 须为 X.Y.Z[-后缀]（得到 '$versionName'）")
        val (major, minor, patch) = match.destructured.toList().map(String::toInt)
        if (major > 2000 || minor > 99 || patch > 99) {
            throw GradleException("fluxdown.version 超出 versionCode 编码范围（major ≤ 2000，minor / patch ≤ 99）：$versionName")
        }
        val code = major * 1_000_000 + minor * 10_000 + patch * 100
        // Android 要求 versionCode 为正整数；0.0.0 会产出无法覆盖安装任何正式包的 APK。
        if (code <= 0) {
            throw GradleException("fluxdown.version 须大于 0.0.0（versionCode 必须为正）：$versionName")
        }
        return code
    }
}

val appVersionName: String = providers.gradleProperty("fluxdown.version").orElse("0.1.0").get()

val abiList: List<String> = providers.gradleProperty("fluxdown.abis").orElse("arm64-v8a,x86_64").get()
    .split(',').map { it.trim() }.filter { it.isNotEmpty() }

val signingEnvNames = listOf(
    "FLUXDOWN_ANDROID_KEYSTORE",
    "FLUXDOWN_ANDROID_KEYSTORE_PASSWORD",
    "FLUXDOWN_ANDROID_KEY_ALIAS",
    "FLUXDOWN_ANDROID_KEY_PASSWORD",
)

/** 齐全时为变量名 → 值；全缺为 null。 */
val releaseSigning: Map<String, String>? = run {
    val present = signingEnvNames.mapNotNull { name ->
        providers.environmentVariable(name).orNull?.takeIf { it.isNotBlank() }?.let { name to it }
    }.toMap()
    when (present.size) {
        0 -> null
        signingEnvNames.size -> present
        else -> throw GradleException("release 签名环境变量不完整，缺少：${(signingEnvNames - present.keys).joinToString()}")
    }
}

// 系统“应用语言”列表随 assets/i18n/*.json 自动生成（与 GenerateI18nResources 同一映射）。
val i18nLocaleFilters = I18nLocales.locales(rootProject.file("../../assets/i18n")).map(I18nLocales::localeFilter)

android {
    namespace = "com.fluxdown.app"
    compileSdk {
        version = release(37)
    }

    defaultConfig {
        applicationId = "com.fluxdown.app"
        // API 26（Android 8.0）：高版本能力（系统启动画面、生物识别、实时更新）按 SDK_INT 分支降级
        minSdk = 26
        targetSdk = 37
        versionCode = Release.versionCode(appVersionName)
        versionName = appVersionName
        // 只打包 :bridge 实际编译了 libfluxdown_mobile.so 的 ABI（NSH / JNA 的 aar 自带更多 ABI，
        // 留着会让这些设备装得上却在加载引擎时崩溃）。与 :bridge 同源：Gradle 属性 fluxdown.abis。
        ndk {
            abiFilters += abiList
        }
    }

    splits {
        abi {
            isEnable = providers.gradleProperty("fluxdown.splitAbi").map(String::toBoolean).getOrElse(false)
            reset()
            include(*abiList.toTypedArray())
            isUniversalApk = true
        }
    }

    signingConfigs {
        releaseSigning?.let { env ->
            create("release") {
                storeFile = file(env.getValue("FLUXDOWN_ANDROID_KEYSTORE"))
                storePassword = env.getValue("FLUXDOWN_ANDROID_KEYSTORE_PASSWORD")
                keyAlias = env.getValue("FLUXDOWN_ANDROID_KEY_ALIAS")
                keyPassword = env.getValue("FLUXDOWN_ANDROID_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        debug {
            buildConfigField("String", "NSH_DEV_SERVER", "\"$nshDevServer\"")
        }
        release {
            buildConfigField("String", "NSH_DEV_SERVER", "\"\"")
            signingConfig = signingConfigs.findByName("release")
            // 全量 R8（不用实验性的 packageScope）：packageScope 下被范围外代码引用的 kotlin 多文件门面父类
            // （如 SequencesKt__SequenceBuilderKt）保持包私有，子类却被重打包进默认包，启动即 IllegalAccessError。
            // JNA / UniFFI 绑定的保留规则在 :bridge 的 consumer-rules.pro，NSH 的在其 aar 内。
            optimization {
                enable = true
            }
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures {
        buildConfig = true
    }
    androidResources {
        // 生成 localeConfig 供系统“应用语言”设置列出，语言列表随 assets/i18n/*.json 自动生成。
        localeFilters += i18nLocaleFilters
        generateLocaleConfig = true
    }
    packaging {
        // 原生库压缩存放，控制安装包大小（app/CONTRACT.md §5）。
        jniLibs.useLegacyPackaging = true
    }
}

dependencies {
    implementation(project(":core"))
    implementation(project(":bridge"))
    debugImplementation(files(nshSdk.file(if (nshDevServer.isEmpty()) "nsh.aar" else "nsh-dev.aar")).builtBy(fetchNshSdk))
    releaseImplementation(files(nshSdk.file("nsh.aar")).builtBy(fetchNshSdk))
    implementation(libs.androidx.activity)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.datastore.preferences)
    implementation(libs.androidx.webkit)
    implementation(libs.kotlinx.coroutines.android)
    testImplementation(libs.junit)
    testImplementation(libs.kotlinx.coroutines.test)
}
