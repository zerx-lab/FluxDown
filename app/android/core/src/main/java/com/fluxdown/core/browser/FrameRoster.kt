package com.fluxdown.core.browser

/**
 * 一个标签页里与外壳握过手的框架。换页后旧文档的框架收不到消息了，要丢掉：跳转开始时记一次（[expecting]），
 * 新网页换上来时（[arrived]）丢掉那之前登记的。新文档的框架可能比换页回调先握手，所以不能全清。非线程安全。
 *
 * 不经过网络的跳转没有 [expecting]，旧框架留到下一次经过网络的跳转；同一次跳转重复报告换页不会丢新框架。
 */
class FrameRoster<K : Any, V : Any>(private val max: Int = MAX_FRAMES) {
    private class Entry<V>(val value: V, val generation: Int)

    private val entries = LinkedHashMap<K, Entry<V>>()
    private var generation = 0

    /** 按握手先后。 */
    val values: List<V> get() = entries.values.map { it.value }

    operator fun get(key: K): V? = entries[key]?.value

    /** 同一框架再次握手算最新的。 */
    operator fun set(key: K, value: V) {
        entries.remove(key)
        entries[key] = Entry(value, generation)
        if (entries.size > max) entries.remove(entries.keys.first())
    }

    fun expecting() {
        generation++
    }

    /** @return 丢掉的。 */
    fun arrived(): List<V> = drop { it.generation < generation }

    /** 网页已经不在。 */
    fun clear(): List<V> = drop { true }

    private fun drop(old: (Entry<V>) -> Boolean): List<V> {
        val lost = ArrayList<V>()
        entries.values.removeAll { entry -> old(entry).also { if (it) lost += entry.value } }
        return lost
    }

    private companion object {
        const val MAX_FRAMES = 256
    }
}
