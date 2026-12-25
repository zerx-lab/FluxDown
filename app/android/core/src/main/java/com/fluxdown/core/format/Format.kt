package com.fluxdown.core.format

import java.util.Locale
import kotlin.math.ceil

/** 数值与单位分离（数字与单位拆成两个 Text，避免换行把单位孤立到下一行）。 */
data class Measure(val value: String, val unit: String) {
    override fun toString(): String = "$value $unit"
}

enum class FileSizeUnits(
    val wire: String,
    private val labels: Array<String>,
) {
    Legacy("legacy", arrayOf("B", "KB", "MB", "GB", "TB")),
    Iec("iec", arrayOf("B", "KiB", "MiB", "GiB", "TiB"));

    private val rateLabels = Array(labels.size) { "${labels[it]}/s" }
    internal val maxPower: Int get() = labels.lastIndex

    fun byteLabel(power: Int): String = labels[power]
    fun rateLabel(power: Int): String = rateLabels[power]

    companion object {
        fun of(value: String?): FileSizeUnits = entries.firstOrNull { it.wire == value } ?: Legacy
    }
}

/** 速度单位（本设备偏好 `mobile.speed_unit`）。 */
enum class SpeedUnit(val wire: String) {
    Bytes("bytes"),
    Bits("bits");

    companion object {
        fun of(value: String?): SpeedUnit = entries.firstOrNull { it.wire == value } ?: Bytes
    }
}

object Format {
    /** 本设备的显示单位；偏好载入与变化时由外壳写入。 */
    @Volatile
    var fileSizeUnits: FileSizeUnits = FileSizeUnits.Legacy

    @Volatile
    var speedUnit: SpeedUnit = SpeedUnit.Bytes

    private val bitRateLabels = arrayOf("bps", "Kbps", "Mbps", "Gbps")

    /** 1024 进制；≥100 不保留小数、≥10 保留 1 位、否则 2 位；B 不带小数；≤0 → "0 B"。 */
    fun bytes(n: Long): Measure = bytes(n, fileSizeUnits)

    fun bytes(n: Long, style: FileSizeUnits): Measure = measure(n, style, rate = false)

    private fun measure(n: Long, style: FileSizeUnits, rate: Boolean): Measure {
        if (n <= 0) return Measure("0", "B")
        var v = n.toDouble()
        var i = 0
        while (v >= 1024 && i < style.maxPower) {
            v /= 1024
            i++
        }
        val label = if (rate) style.rateLabel(i) else style.byteLabel(i)
        if (i == 0) return Measure(n.toString(), label)
        val digits = when {
            v >= 100 -> 0
            v >= 10 -> 1
            else -> 2
        }
        return Measure(String.format(Locale.ROOT, "%.${digits}f", v), label)
    }

    /** 比特按 1000 进制，最多一位小数，整数不带 `.0`（1 000 000 B/s = 8 Mbps）；与界面的 `fmt.speed` 一致。 */
    private fun bitRate(bytesPerSecond: Long): Measure {
        var v = maxOf(bytesPerSecond, 0) * 8.0
        var i = 0
        while (v >= 1000 && i < bitRateLabels.lastIndex) {
            v /= 1000
            i++
        }
        val tenths = Math.round(v * 10)
        val value = if (tenths % 10 == 0L) "${tenths / 10}" else "${tenths / 10}.${tenths % 10}"
        return Measure(value, bitRateLabels[i])
    }

    /** 每秒字节数 → 速度文字，单位跟随 [speedUnit]。空闲为 0。 */
    fun speed(bytesPerSecond: Long): Measure = when (speedUnit) {
        SpeedUnit.Bytes -> if (bytesPerSecond > 0) measure(bytesPerSecond, fileSizeUnits, rate = true) else Measure("0", "B/s")
        SpeedUnit.Bits -> bitRate(bytesPerSecond)
    }

    /**
     * ETA 秒数：速度 ≤0、总大小未知、已完成或超过 24h → null（UI 显示「—」）。
     */
    fun etaSeconds(downloaded: Long, total: Long, speed: Long): Long? {
        if (speed <= 0 || total <= 0 || downloaded >= total) return null
        val s = ceil((total - downloaded).toDouble() / speed).toLong()
        return if (s in 1..86_400) s else null
    }
}
