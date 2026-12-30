import FluxDomain
import Foundation

// 手动环境工具的可见性与动作门控。

nonisolated enum DiagnosticsLogic {
    /// 桌面专属检查项（NMH、协议 / 文件关联、自启、系统通知、root 运行）：iOS 与 Web 一样隐藏（`parity.md` §2.16）。
    static let desktopOnlyChecks: Set<String> = [
        "nmh_binary", "nmh_manifest", "nmh_browser", "nmh_relay", "nmh_launch", "nmh_policy", "nmh_ownership",
        "nmh_comspec", "url_protocol", "torrent_association", "autostart", "notifications", "elevated_run",
    ]

    /// 需要桌面会话的修复动作：不提供按钮。
    static let desktopOnlyActions: Set<String> = [
        "reregister", "use_this_install", "register", "open_log_dir", "openLogDir", "test_notification",
        "fix_dir_access", "enable_autostart", "open_settings", "fix_comspec",
    ]

    /// `delete_files` → `DeleteFiles`（同 Web `camel`）：拼 `doctorCheck{Camel(id)}` 等文案键。
    static func camel(_ value: String) -> String {
        value.split(separator: "_", omittingEmptySubsequences: false)
            .map { $0.isEmpty ? "" : $0.prefix(1).uppercased() + $0.dropFirst() }
            .joined()
    }

    static func visibleChecks(_ checks: [DiagnosticCheckDto]) -> [DiagnosticCheckDto] {
        #if FULL_FLAVOR
        checks.filter { !desktopOnlyChecks.contains($0.id) }
        #else
        checks.filter { check in
            switch check.id {
            case "app_listener", "local_server", "daemon", "daemon_startup", "log_dir", "save_dir",
                 "queue_save_dir", "rss_save_dir", "category_save_dir", "data_dir": true
            default: false
            }
        }
        #endif
    }

    /// 检查项上可用的修复：非桌面专属，且有动作文案（`doctorAction{Camel}`）——没有文案的动作不做成按钮。
    static func repair(for check: DiagnosticCheckDto, hasLabel: (String) -> Bool) -> DiagnosticRepairParams? {
        guard let repair = check.repair, !desktopOnlyActions.contains(repair.action),
              hasLabel(actionKey(repair.action)) else { return nil }
        #if !FULL_FLAVOR
        guard repair.action == "enable_service" else { return nil }
        #endif
        return repair
    }

    static func checkKey(_ id: String) -> String { "doctorCheck" + camel(id) }
    static func hintKey(_ hint: String) -> String { "doctorHint" + camel(hint) }
    static func actionKey(_ action: String) -> String { "doctorAction" + camel(action) }

    static func levelKey(_ level: DiagnosticLevel) -> String {
        switch level {
        case .ok: "doctorLevelOk"
        case .warn: "doctorLevelWarn"
        case .error: "doctorLevelError"
        case .info, .unknown: "doctorLevelInfo"
        }
    }

    /// 修复失败的可操作说明键（同 GPUI `doctor::repair_outcome` / Web `REPAIR_REASON_KEYS`）；其余回退通用文案。
    static func repairErrorKey(reason: String?) -> String? {
        switch reason {
        case "elevationCancelled": "doctorRepairCancelled"
        case "elevationUnavailable": "doctorRepairUnavailable"
        case "runningElevated": "doctorRepairRunningElevated"
        case "repairIncomplete": "doctorRepairIncomplete"
        case "repairNotApplicable": "doctorRepairNotApplicable"
        default: nil
        }
    }

    static func issueCount(_ checks: [DiagnosticCheckDto]) -> Int {
        checks.filter { $0.level.isIssue }.count
    }
}
