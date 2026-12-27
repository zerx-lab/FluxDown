package com.fluxdown.core.browser

import java.net.URI
import java.net.URISyntaxException

/** 浏览器应当使用的出口：与下载引擎的全局代理设置一致。 */
sealed interface BrowserProxy {
    /** 没有指定代理，用系统的网络设置。 */
    data object System : BrowserProxy

    /** [rules] 依次尝试；空表示直连。凭据在代理要求登录时给出，不写日志。 */
    data class Override(
        val rules: List<String>,
        val bypass: List<String> = emptyList(),
        val endpoint: Endpoint? = null,
    ) : BrowserProxy

    /** WebView 用不了这种代理。 */
    data object Unsupported : BrowserProxy

    class Endpoint(val host: String, val username: String, val password: String) {
        override fun equals(other: Any?) =
            other is Endpoint && host == other.host && username == other.username && password == other.password

        override fun hashCode() = host.hashCode() * 31 + username.hashCode()

        /** 不带出凭据。 */
        override fun toString() = "Endpoint"
    }

    companion object {
        /** 直连；引擎的单协议代理设置与 WebView 用同一种写法。 */
        private const val DIRECT = "direct://"

        /** [config] 是主机设置；键名见 `native/protocol/src/daemon_config.rs`。 */
        fun of(config: Map<String, String>): BrowserProxy {
            val bypass = bypassRules(config["proxy_no_list"].orEmpty())
            // 只对 HTTP 与 HTTPS 生效的代理优先于全局设置，不论全局是否开启。
            val override = config["proxy_protocol_http"]?.trim().orEmpty()
            if (override.equals(DIRECT, ignoreCase = true)) return Override(emptyList())
            if (override.isNotEmpty()) return (fromUrl(override) ?: return Unsupported).toProxy(bypass, fallback = false)
            return when (config["proxy_mode"]) {
                "manual" -> (manual(config) ?: return System).toProxy(bypass, fallback = false)
                "auto" -> (manual(config) ?: return System).toProxy(bypass, fallback = true)
                else -> System
            }
        }

        private class Server(val scheme: String, val host: String, val port: Int, val username: String, val password: String) {
            fun toProxy(bypass: List<String>, fallback: Boolean): BrowserProxy {
                // Chromium 不支持需要登录的 SOCKS 代理，连接只会失败。
                if (username.isNotEmpty() && scheme.startsWith("socks")) return Unsupported
                val address = if (':' in host) "[$host]" else host
                val rules = listOf("$scheme://$address:$port") + if (fallback) listOf(DIRECT) else emptyList()
                return Override(rules, bypass, Endpoint(host, username, password).takeIf { username.isNotEmpty() })
            }
        }

        private fun manual(config: Map<String, String>): Server? {
            val host = config["proxy_host"]?.trim()?.removeSurrounding("[", "]").orEmpty()
            val port = config["proxy_port"]?.trim()?.toIntOrNull()?.takeIf { it in 1..65535 }
            if (!isHost(host) || port == null) return null
            val scheme = config["proxy_type"]?.takeIf { it in SCHEMES } ?: "http"
            return Server(scheme, host, port, config["proxy_username"].orEmpty(), config["proxy_password"].orEmpty())
        }

        private fun fromUrl(text: String): Server? {
            val uri = try {
                URI(text)
            } catch (_: URISyntaxException) {
                return null
            }
            val scheme = when (val value = uri.scheme?.lowercase()) {
                "socks5h" -> "socks5"
                else -> value?.takeIf { it in SCHEMES } ?: return null
            }
            val host = uri.host?.removeSurrounding("[", "]")?.takeIf(::isHost) ?: return null
            if (uri.port !in 1..65535) return null
            val user = uri.userInfo.orEmpty()
            return Server(scheme, host, uri.port, user.substringBefore(':'), user.substringAfter(':', ""))
        }

        /** 与引擎的写法一致：`example.com` 也包含子域名，网段可以缩写。 */
        internal fun bypassRules(list: String): List<String> = list.split(',', ';').flatMap { raw ->
            val entry = raw.trim()
            when {
                entry.isEmpty() -> emptyList()
                entry.equals("<local>", ignoreCase = true) -> listOf("<local>", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
                entry == "*" -> listOf("*")
                '/' in entry -> listOfNotNull(network(entry))
                NUMERIC_PREFIX.matches(entry) -> listOf(entry)
                else -> {
                    val name = entry.removePrefix("*.").removePrefix(".")
                    when {
                        !isHost(name) -> emptyList()
                        ':' in name -> listOf("[$name]")
                        IPV4.matches(name) -> listOf(name)
                        else -> listOf(name, "*.$name")
                    }
                }
            }
        }.distinct()

        private fun network(entry: String): String? {
            val (address, bits) = entry.split('/', limit = 2)
            val length = bits.toIntOrNull() ?: return null
            if (':' in address) return entry.takeIf { isHost(address) && length in 0..128 }
            val octets = address.split('.')
            if (octets.size > 4 || length !in 0..32 || octets.any { (it.toIntOrNull() ?: -1) !in 0..255 }) return null
            return (octets + List(4 - octets.size) { "0" }).joinToString(".") + "/$length"
        }

        private fun isHost(value: String) = value.isNotEmpty() && HOST.matches(value)

        private val SCHEMES = setOf("http", "https", "socks4", "socks5")
        private val HOST = Regex("[\\p{L}\\p{N}._:-]+")
        private val IPV4 = Regex("\\d{1,3}(\\.\\d{1,3}){3}")

        /** `192.168.*` */
        private val NUMERIC_PREFIX = Regex("(\\d{1,3}\\.){1,3}\\*")
    }
}
