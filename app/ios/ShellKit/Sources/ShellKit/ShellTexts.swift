import Foundation

/// 外壳自己要显示的文字（系统通知、续跑任务、外壳弹出的系统提示框）。
///
/// 键与仓库 `assets/i18n/*.json` 相同。`app/ios/scripts/shell-strings.ts` 按本枚举
/// 裁出各语言子集放进应用包：每行只写一个 `case`，不写原始值；行尾标 `// full` 的只进完整版（提到种子的文案）。
public enum TextKey: String, CaseIterable, Sendable {
    // 通知
    case downloadCompleted
    case subtitleError
    case mobileNotifCompletedSummary
    case mobileNotifFailedSummary
    case mobileNotifSelectionTitle
    case mobileNotifSelectionBody
    case mobileNotifSelectionBodyGeneric
    case mobileNotifFileConflictBody
    case fileConflictTitle
    case fileExistsRename
    case mobileNotifActionOpen
    case mobileNotifActionShare
    case mobileNotifActionUseDefault
    case doctorTestNotificationTitle
    case doctorTestNotificationBody

    // 续跑任务
    case fgServiceActiveTitleOne
    case fgServiceActiveTitleOther
    case mobileDlNotifWaiting
    case mobileDlNotifRemaining
    case etaSeconds
    case etaMinutes
    case etaHours

    // 界面停止运行
    case accountErrorUnknown
    case mobileRetry

    // 外部唤起
    case unsupportedDropHintGeneric
    case confirm
    case unsupportedDropHint // full
    case torrentImportReadFailed // full
    case torrentImportEmpty // full
    case torrentImportTooLarge // full
    case torrentImportNotTorrent // full
    case torrentImportUnconfirmed // full
    case appTorrentExpired // full

    case appFailPermission

    // 文件与目录
    case appStorageFull
    case mobileFileNotFound
    case mobileOpenFileFailed
    case mobileLocalFolderReadFailed
    case mobileLocalFolderNameInvalid
    case mobileLocalFolderNameTooLong
    case mobileLocalFolderCreateFailed
    case appImportTooLarge
    case appImportNotText
    case appFileSaveFailed
    case appFolderOutsideDocuments
    case appFilesAppUnavailable
    case appShareFileMissing
    case appShareFolder
    case offlineTorrentUnreadable

    // 系统能力、图片与诊断
    case mobileNoBrowser
    case mobileNoSettingsApp
    case appAuthUnavailable
    case appClipboardBlocked
    case accountAvatarInvalid
    case appPhotoUnavailable
    case appQrTooLong
    case logExportFailed
    case mobileLogExportCleartext
    case mobileDiagLocalNetHint
    case localServiceActionFailed

    // 任务失败原因
    case appFailRefused
    case appFailLogin
    case appFailChallenge
    case appFailGone
    case appFailBusy
    case appFailServer
    case appFailSpace
    case appFailStorage
    case appFailUnrecorded
    case appFailChecksum
    case appFailTouched
    case appFailChanged
    case appFailNoSource
    case appFailDns
    case appFailTls
    case appFailCut
    case appFailStalled
    case appFailNetwork
    case appFailUnknown
    case taskErrorPostOnlyEndpoint
    case taskErrorPostOnlyResume
    case taskErrorBrowserOnlyResume
    case taskErrorBrowserHandoffSourceMissing
    case taskErrorHtmlChanged
    case taskErrorUnverifiedSource
    case taskErrorHlsReplacementInvalid
    case taskErrorHlsReplacementTooLarge
    case taskErrorUnexpectedHtml
}

/// 一种语言的文案表：缺键或空值回退英文，再缺返回键名（便于发现漏键）。
public struct ShellTexts: Sendable {
    /// 与 JSON 文件名一致，如 `zh`、`zh-TW`、`pt-BR`。
    public let language: String
    private let table: [String: String]
    private let fallback: [String: String]

    public init(language: String, table: [String: String], fallback: [String: String] = [:]) {
        self.language = language
        self.table = table
        self.fallback = fallback
    }

    /// - Parameters:
    ///   - directory: 各语言 JSON 所在目录。
    ///   - selected: 应用内选定的语言；nil = 跟随 `preferred`。
    ///   - preferred: 系统首选语言，按优先级。
    public init(directory: URL, selected: String?, preferred: [String]) throws {
        let files = try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)
        let available = Set(files.filter { $0.pathExtension == "json" }.map { $0.deletingPathExtension().lastPathComponent })
        let language = Self.resolve(selected.map { [$0] + preferred } ?? preferred, available: available)
        let english = try Self.load(directory, "en")
        self.init(language: language, table: language == "en" ? english : try Self.load(directory, language), fallback: english)
    }

    private static func load(_ directory: URL, _ language: String) throws -> [String: String] {
        let data = try Data(contentsOf: directory.appendingPathComponent("\(language).json"))
        return try JSONDecoder().decode([String: String].self, from: data)
    }

    public func callAsFunction(_ key: TextKey, _ args: [String: String] = [:]) -> String {
        let name = key.rawValue
        var text = table[name] ?? ""
        if text.isEmpty { text = fallback[name] ?? "" }
        guard !text.isEmpty else { return name }
        for (placeholder, value) in args {
            text = text.replacingOccurrences(of: "{\(placeholder)}", with: value)
        }
        return text
    }

    /// 逐个首选语言匹配：精确 → 中文简繁 → 主语言 → 同主语言其他地区；都没有则看下一个，最后英文。
    public static func resolve(_ preferred: [String], available: Set<String>) -> String {
        func named(_ code: String) -> String? {
            available.first { $0.caseInsensitiveCompare(code) == .orderedSame }
        }
        for tag in preferred {
            let code = tag.replacingOccurrences(of: "_", with: "-").lowercased()
            if let match = named(code) { return match }
            let parts = code.split(separator: "-").map(String.init)
            guard let base = parts.first else { continue }
            if base == "zh" {
                let traditional = parts.dropFirst().contains { ["hant", "tw", "hk", "mo"].contains($0) }
                if let match = named(traditional && !parts.contains("hans") ? "zh-TW" : "zh") { return match }
            }
            if let match = named(base) { return match }
            if let match = available.sorted().first(where: { $0.lowercased().hasPrefix("\(base)-") }) { return match }
        }
        return "en"
    }
}
