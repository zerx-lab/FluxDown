package com.fluxdown.core.browser

import java.util.Base64

/**
 * 一个数据分区里用户放行过的证书错误。WebView 也按分区记住放行，之后不再报错，
 * 所以别的标签页要靠这里才知道连接并不安全。两边必须一起清除。
 */
class CertificateExceptions {
    /** 主机 → 证书摘要 → 原因。换了证书要重新询问。 */
    private val hosts = HashMap<String, LinkedHashMap<String, String>>()

    fun allow(host: String, certificate: String, reason: String) {
        hosts.getOrPut(host) { LinkedHashMap() }[certificate] = reason
    }

    fun allows(host: String, certificate: String): Boolean = hosts[host]?.containsKey(certificate) == true

    /** 放行过的主机最近一次的错误原因；没有放行过时为 null。 */
    fun reason(host: String): String? = hosts[host]?.values?.lastOrNull()

    fun clear() = hosts.clear()
}

/** 一个标签页自己确认过的主机：别的标签页放行过的，在这里首次访问时仍要先说明。 */
class TabCertificates(private val shared: CertificateExceptions) {
    private class Refused(val host: String, val certificate: String?, val reason: String)

    private val confirmed = LinkedHashSet<String>()
    private var refused: Refused? = null

    /** 随标签页的状态保存。 */
    val confirmedHosts: List<String> get() = confirmed.toList()

    fun restore(hosts: List<String>) {
        confirmed += hosts
    }

    fun accepts(host: String, certificate: String): Boolean = host in confirmed && shared.allows(host, certificate)

    fun refuse(host: String, certificate: String, reason: String) {
        refused = Refused(host, certificate, reason)
    }

    /** 别的标签页放行过、这个标签页还没确认：记为拒绝并返回原因。可以打开时为 null。 */
    fun refuseUnconfirmed(url: String): String? {
        val host = secureHost(url)?.takeUnless { it in confirmed } ?: return null
        val reason = shared.reason(host) ?: return null
        refused = Refused(host, null, reason)
        return reason
    }

    /** 用户选了「仅本次继续」。@return 有没有等待确认的证书。 */
    fun proceed(): Boolean {
        val refused = refused ?: return false
        this.refused = null
        confirmed += refused.host
        if (refused.certificate != null) shared.allow(refused.host, refused.certificate, refused.reason)
        return true
    }

    fun isExcepted(url: String): Boolean = secureHost(url)?.let(shared::reason) != null

    private fun secureHost(url: String) = if (url.startsWith("https:", ignoreCase = true)) BrowserLinks.hostOf(url) else null
}

/** 用户在 HTTP 登录框里填过的账号，按来源记在内存里；下载由引擎重新请求，要自己带上。 */
class SiteLogins {
    private val headers = HashMap<String, String>()

    fun remember(origin: String, username: String, password: String) {
        headers[origin] = "Basic " + Base64.getEncoder().encodeToString("$username:$password".toByteArray())
    }

    fun forget(origin: String) {
        headers.remove(origin)
    }

    /** 请求 [url] 要带的 `Authorization`；只给同源的地址。 */
    fun authorization(url: String): String? = BrowserLinks.originOf(url)?.let(headers::get)

    fun clear() = headers.clear()

    companion object {
        /** 登录框只给出主机名：从正在打开与正在显示的地址里认出来源，认不出时为 null。 */
        fun originOf(host: String, addresses: List<String?>): String? {
            val name = host.lowercase().removeSurrounding("[", "]")
            return addresses.firstOrNull { it != null && BrowserLinks.hostOf(it) == name }?.let(BrowserLinks::originOf)
        }
    }
}
