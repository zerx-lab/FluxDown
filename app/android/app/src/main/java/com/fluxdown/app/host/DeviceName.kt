package com.fluxdown.app.host

import android.content.Context
import android.os.Build
import android.provider.Settings

/** 本机的显示名：系统设置里的设备名称（厂商出厂即填），读不到再用厂商加机型。 */
internal fun deviceName(context: Context): String {
    val chosen = Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)?.trim()
    if (!chosen.isNullOrEmpty()) return chosen
    val model = Build.MODEL.orEmpty().trim()
    val manufacturer = Build.MANUFACTURER.orEmpty().trim().replaceFirstChar { it.titlecase() }
    return when {
        model.isEmpty() -> manufacturer.ifEmpty { "Android" }
        manufacturer.isEmpty() || model.startsWith(manufacturer, ignoreCase = true) -> model
        else -> "$manufacturer $model"
    }
}
