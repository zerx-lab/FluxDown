import Foundation
import LocalAuthentication
import ShellKit
import UIKit
import UniformTypeIdentifiers
import UserNotifications

/// 权限、系统设置、屏幕常亮、剪贴板（CONTRACT §3.6）与设备验证（§3.4）。
final class SystemDomain: ShellDomain {
    /// 敏感内容（访问令牌、密钥）留在剪贴板里的时间。
    private static let sensitiveLifetime: TimeInterval = 120

    private let shell: Shell
    private let localNetwork: LocalNetworkPermission
    private var awake = InterfaceClaims<ObjectIdentifier>()

    init(_ shell: Shell) {
        self.shell = shell
        localNetwork = LocalNetworkPermission(shell.lifecycle)
        shell.lifecycle.changed.observe { [unowned self] _ in updateIdleTimer() }
        shell.interfaces.visibilityChanged.observe { [unowned self] _ in updateIdleTimer() }
    }

    func register(_ calls: CallTable) {
        calls.on(.permissionStatus) { [unowned self] request in
            try await permission(request, notifications: Self.notificationState, localNetwork: localNetwork.status)
        }
        calls.on(.permissionRequest) { [unowned self] request in
            try await permission(request, notifications: Self.requestNotifications, localNetwork: localNetwork.request)
        }
        calls.on(.systemOpenSettings) { [unowned self] request in
            try await openSettings(try request.arguments.string("page"))
            return .null
        }
        calls.on(.systemOpenUrl) { [unowned self] request in
            guard let url = ExternalLink.url(try request.arguments.string("url")) else {
                throw BridgeFailure.invalid("only http, https and mailto links can be opened")
            }
            guard await UIApplication.shared.open(url) else {
                throw shell.texts.failure(.notFound, .mobileNoBrowser)
            }
            return .null
        }
        calls.on(.systemKeepAwake) { [unowned self] request in
            guard request.isCurrent else { throw BridgeFailure.cancelled }
            awake.set(ObjectIdentifier(request.interface), try request.arguments.bool("on"))
            updateIdleTimer()
            return .null
        }
        // 契约给磁贴单列了「不支持」这个结果，不是错误。
        calls.on(.tileRequest) { _ in ["result": "unsupported"] }
        calls.on(.secureAuthenticate) { [unowned self] request in
            ["ok": .bool(try await authenticate(try request.arguments.string("reason")))]
        }
        calls.on(.clipboardRead) { [shell] _ in
            switch await Self.clipboardText() {
            case .text(let text): return ["text": .string(text)]
            case .empty: return ["text": .null]
            case .blocked: throw shell.texts.failure(.unavailable, .appClipboardBlocked)
            }
        }
        calls.on(.clipboardWrite) { request in
            let text = try request.arguments.text("text")
            Self.copy(text, isSensitive: try request.arguments.optionalBool("sensitive") ?? false)
            return .null
        }
    }

    func interfaceDidReset(_ interface: NshHost) {
        awake.set(ObjectIdentifier(interface), false)
        updateIdleTimer()
    }

    // MARK: - 屏幕常亮

    /// 只在应用位于前台、提出要求的界面看得见时常亮。
    private func updateIdleTimer() {
        let visible = shell.interfaces.all.lazy.filter(\.isVisible).map { ObjectIdentifier($0) }
        let stays = shell.lifecycle.isForeground && awake.isActive(visible: visible)
        if UIApplication.shared.isIdleTimerDisabled != stays { UIApplication.shared.isIdleTimerDisabled = stays }
    }

    // MARK: - 权限

    private func permission(
        _ request: HostRequest,
        notifications: () async -> PermissionState,
        localNetwork: () async -> PermissionState
    ) async throws -> JSONValue {
        let state = switch try request.arguments.string("name") {
        case "notifications": await notifications()
        case "localNetwork": await localNetwork()
        case "allFiles", "batteryUnrestricted": PermissionState.unsupported
        default: throw BridgeFailure.invalid("unknown permission")
        }
        return ["state": .string(state.rawValue)]
    }

    private static func notificationState() async -> PermissionState {
        switch await UNUserNotificationCenter.current().notificationSettings().authorizationStatus {
        case .authorized, .provisional, .ephemeral: .granted
        case .denied: .denied
        default: .undetermined
        }
    }

    /// 系统只询问一次；之后直接给出现状。
    private static func requestNotifications() async -> PermissionState {
        do {
            _ = try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge])
        } catch {
            ShellLog.app.failure("request notifications", error)
        }
        return await notificationState()
    }

    // MARK: - 系统界面

    private func openSettings(_ page: String) async throws {
        let address = switch page {
        case "app": UIApplication.openSettingsURLString
        case "notifications": UIApplication.openNotificationSettingsURLString
        case "promoted", "defaultLinks", "battery": throw BridgeFailure.unsupported("system.openSettings \(page)")
        default: throw BridgeFailure.invalid("unknown settings page")
        }
        guard let url = URL(string: address), await UIApplication.shared.open(url) else {
            throw shell.texts.failure(.unavailable, .mobileNoSettingsApp)
        }
    }

    /// 生物识别或设备密码。没有设置密码时无从验证，直接放行。
    private func authenticate(_ reason: String) async throws -> Bool {
        do {
            return try await LAContext().evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason)
        } catch let error as LAError {
            switch error.code {
            case .passcodeNotSet: return true
            case .userCancel, .appCancel, .systemCancel, .authenticationFailed: return false
            default: throw shell.texts.failure(.unavailable, .appAuthUnavailable, cause: "LAError \(error.code.rawValue)")
            }
        }
    }

    // MARK: - 剪贴板

    private enum Clipboard {
        case text(String)
        case empty
        /// 有文字，但读不到：用户或系统设置不允许。
        case blocked
    }

    /// 系统可能先询问用户，内容也可能要从另一台设备传来，两者都会阻塞读取。
    @concurrent
    private static func clipboardText() async -> Clipboard {
        let pasteboard = UIPasteboard.general
        guard pasteboard.hasStrings || pasteboard.hasURLs else { return .empty }
        let text = pasteboard.hasStrings ? pasteboard.string : pasteboard.url?.absoluteString
        return text.map(Clipboard.text) ?? .blocked
    }

    /// 敏感内容不经「通用剪贴板」传到其他设备，过期后由系统清除。
    private static func copy(_ text: String, isSensitive: Bool) {
        guard isSensitive else {
            UIPasteboard.general.string = text
            return
        }
        UIPasteboard.general.setItems(
            [[UTType.utf8PlainText.identifier: text]],
            options: [.localOnly: true, .expirationDate: Date.now.addingTimeInterval(sensitiveLifetime)]
        )
    }
}
