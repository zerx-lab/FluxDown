package com.fluxdown.core.update

/**
 * 一个安装包的签名证书摘要。
 *
 * @param signingInfo `PackageInfo.signingInfo` 的当前签名者；部分系统读安装包文件时不填。
 * @param signatures 旧字段 `PackageInfo.signatures`，只在 [signingInfo] 为空时使用。
 * @param history 单签名者的轮换链，含当前证书；没有时为空。
 */
class PackageSigners(signingInfo: Set<String>, signatures: Set<String>, val history: Set<String> = emptySet()) {
    /** 当前签名者；空集表示系统没有给出证书，不表示没有签名。 */
    val current: Set<String> = signingInfo.ifEmpty { signatures }
}

/** 更新包与已安装应用的签名比较。只有 [Same] 可以安装。 */
enum class SignerMatch {
    Same,

    /** 两边的证书都读到了，而且不一致：包不可用。 */
    Different,

    /** 至少一边读不到证书：无法判断，不能说明包有问题。 */
    Unreadable;

    companion object {
        /** [archive] 的签名与 [installed] 相同，或者由它轮换而来。 */
        fun of(installed: PackageSigners, archive: PackageSigners): SignerMatch = when {
            installed.current.isEmpty() || archive.current.isEmpty() -> Unreadable
            archive.current == installed.current || archive.history.containsAll(installed.current) -> Same
            else -> Different
        }
    }
}
