package com.fluxdown.app.host

import com.fluxdown.app.browser.BrowserDomain
import com.fluxdown.app.capture.CaptureDomain
import com.fluxdown.app.data.SavedHosts
import com.fluxdown.app.diag.DiagnosticsDomain
import com.fluxdown.app.export.ExportDomain
import com.fluxdown.app.files.FilesDomain
import com.fluxdown.app.image.ImageDomain
import com.fluxdown.app.lan.LanDomain
import com.fluxdown.app.plugins.PluginDomain
import com.fluxdown.app.service.NotificationDomain
import com.fluxdown.app.system.SystemDomain
import com.fluxdown.app.update.UpdateDomain

/** 全部领域；新增领域在这里加一行。登记与启动都按这个顺序。 */
internal fun hostDomains(context: HostContext, links: HostLinks, roster: SavedHosts): List<HostDomain> = listOf(
    InterfaceDomain(),
    SessionDomain(links.sessions),
    HostUpdateDomain(context),
    HostsDomain(context, roster),
    PrefsDomain(context),
    FilesDomain(context),
    CaptureDomain(context),
    NotificationDomain(context),
    ExportDomain(context),
    SystemDomain(context),
    UpdateDomain(context),
    DiagnosticsDomain(context),
    ImageDomain(context),
    LanDomain(context),
    BrowserDomain(context),
    PluginDomain(context),
)
