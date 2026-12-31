package com.fluxdown.core.browser

import java.util.UUID

/**
 * 长按到的、只在网页内存里的图片。`data:` 地址可能有几 MB，只给界面一个短凭据；界面原样交回时换成原地址。
 * 凭据只在所在标签页有效，换页或再次长按后作废；作废的凭据不是任何可下载的地址，下载时按「只有网页里才有」说明。
 */
class MemoryImage {
    private var held: Pair<String, String>? = null

    fun hold(url: String): String {
        val token = "$PREFIX${UUID.randomUUID()}"
        held = token to url
        return token
    }

    /** [address] 是当前的凭据时返回图片的地址，否则原样返回。 */
    fun resolve(address: String): String = held?.takeIf { it.first == address }?.second ?: address

    fun clear() {
        held = null
    }

    companion object {
        private const val PREFIX = "fluxdown-memory:"

        /** 内容只在网页里的图片地址。 */
        fun isInMemory(url: String): Boolean = BrowserLinks.isBlob(url) || url.startsWith("data:", ignoreCase = true)
    }
}
