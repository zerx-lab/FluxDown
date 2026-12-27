package com.fluxdown.core.capture

import com.fluxdown.core.store.HostState

/**
 * 当前主机是其他设备时，用来认出设备规则指的就是这部手机。手机不监听端口，其他主机发不过来，应当直接在本机建任务。
 *
 * [fingerprint] 见 [fingerprintOf]，不写日志；[state] 是本机主机的状态；[needsFolderGuide] 见 [PublicDownloadGuide]。
 */
class ThisPhone(private val fingerprint: String?, val state: HostState, val needsFolderGuide: Boolean = false) {
    /** [targetId] 为 `cloud:<deviceId>` 或 `link:<指纹>`。 */
    fun owns(targetId: String): Boolean = when {
        targetId.startsWith(DispatchTarget.LINK_PREFIX) -> targetId.removePrefix(DispatchTarget.LINK_PREFIX) == fingerprint
        targetId.startsWith(DispatchTarget.CLOUD_PREFIX) -> {
            val deviceId = targetId.removePrefix(DispatchTarget.CLOUD_PREFIX)
            state.cloudDevices.any { it.isCurrent && it.deviceId == deviceId }
        }
        else -> false
    }

    companion object {
        /** 配对得到的凭据：`fdl1.<签发方指纹>.<校验>`，签发方就是这部手机。 */
        private val CREDENTIAL = Regex("""fdl1\.([^.\s]+)\.[^.\s]+""")

        /** 从当前主机的访问密钥里取出这部手机的指纹；普通访问密钥里没有，返回 null。 */
        fun fingerprintOf(accessKey: String?): String? = accessKey?.let(CREDENTIAL::matchEntire)?.groupValues?.get(1)
    }
}
