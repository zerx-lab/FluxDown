import Foundation

/// 外部请求的去向：免打扰与按扩展名选设备在外壳完成，其余交给界面确认。规则同 Android `CapturePlanner`。
public enum CapturePlan: Equatable, Sendable {
    /// 交给用户确认；命中不同设备的链接各成一个请求。
    case confirm([CaptureRequest])
    /// 在当前主机建任务。
    case create(SilentTask)
    /// 当前主机是远端，规则指向这部手机：直接在本机建任务，不经过远端。
    case createOnPhone(SilentTask)
    case dispatch(DispatchOrder)

    /// 规则（偏好都取自当前主机）：
    /// 1. 命中扩展名规则、设备可用：免打扰已开 → 下发到该设备；没有开 → 带着目标去确认；
    /// 2. 命中规则但请求带 Cookie 等本机上下文 → 换设备无法复现，不给目标，去确认并说明原因；
    /// 3. 命中的设备现在不可用 → 保留目标，去确认并说明原因；
    /// 4. 没有命中规则且免打扰已开 → 在当前主机直接建任务；
    /// 5. 来源要求先确认、内容有歧义、一次多条、带种子文件、目录不可用、主机没连上 → 一律确认；
    /// 6. 命中的设备就是这部手机 → 不用下发，第 2 条不适用；保存目录、队列等取本机的设置，本机没连上按第 3 条。
    ///
    /// - Parameter phone: 当前主机就是本机时为 nil。
    public static func make(_ request: CaptureRequest, host: HostProjection, phone: ThisPhone?) -> CapturePlan {
        let groups = confirmation(request, host: host, phone: phone)
        guard host.isLive, host.bool("download.silent_download", default: false), request.autoStart != false,
              groups.count == 1, let only = groups.first, only.links.count == 1, only.routingError == nil
        else { return .confirm(groups) }
        if let target = only.suggestedTarget {
            if let phone, phone.isTarget(target) {
                return phone.local.flatMap { SilentTask(only, host: $0) }.map(CapturePlan.createOnPhone) ?? .confirm(groups)
            }
            return DispatchOrder(only, target: target, host: host).map(CapturePlan.dispatch) ?? .confirm(groups)
        }
        return SilentTask(only, host: host).map(CapturePlan.create) ?? .confirm(groups)
    }

    /// 不自动处理时交给界面的请求：标上规则命中的设备，按设备分组。
    public static func confirmation(_ request: CaptureRequest, host: HostProjection, phone: ThisPhone?) -> [CaptureRequest] {
        let rules = host.string(CaptureDeviceRules.preferenceKey)
        guard !rules.isEmpty, !request.links.isEmpty else { return [request] }
        var groups: [CaptureRequest] = []
        for link in request.links {
            var part = request
            part.links = [link]
            part.applyRoute(rules, host: host, phone: phone)
            if let index = groups.firstIndex(where: {
                $0.suggestedTarget == part.suggestedTarget && $0.routingError == part.routingError
            }) {
                groups[index].links.append(link)
            } else {
                if !groups.isEmpty { part.id = UUID().uuidString }
                groups.append(part)
            }
        }
        return groups
    }

    /// 结论要不要看本机的状态：命中的可能就是这部手机。云设备是不是它，只有本机的会话知道。
    public static func needsPhone(_ request: CaptureRequest, host: HostProjection, phone: ThisPhone) -> Bool {
        let rules = host.string(CaptureDeviceRules.preferenceKey)
        guard !rules.isEmpty else { return false }
        return request.links.contains { link in
            var part = request
            part.links = [link]
            guard let target = CaptureDeviceRules.target(for: part, rules: rules) else { return false }
            return target.hasPrefix("cloud:") || phone.isTarget(target)
        }
    }
}

/// 当前主机是远端时，用来认出设备规则指向的就是这部手机。
///
/// 手机不监听端口，远端主机发不过来。含本机状态的副本，用完即弃，不要跨 `await` 保存。
public struct ThisPhone: Sendable {
    let fingerprint: String?
    let local: HostProjection?

    /// - Parameters:
    ///   - credential: 当前主机的访问凭据。配对得到的形如 `fdl1.<签发方指纹>.<校验>`，签发方就是这部手机；
    ///     手填的访问密钥里没有指纹。
    ///   - local: 本机会话的状态；没连上时为 nil。
    public init(credential: String?, local: HostProjection?) {
        let parts = credential?.split(separator: ".", omittingEmptySubsequences: false) ?? []
        let isPaired = parts.count == 3 && parts[0] == "fdl1" && !parts[1].isEmpty && !parts[2].isEmpty
        fingerprint = isPaired ? String(parts[1]) : nil
        self.local = local
    }

    func isTarget(_ target: String) -> Bool {
        if let fingerprint, target == "link:\(fingerprint)" { return true }
        return local?.cloudDevices.contains { $0.isCurrent && target == "cloud:\($0.id)" } ?? false
    }
}

extension CaptureRequest {
    fileprivate mutating func applyRoute(_ rules: String, host: HostProjection, phone: ThisPhone?) {
        guard let target = CaptureDeviceRules.target(for: self, rules: rules) else { return }
        if let phone, phone.isTarget(target) {
            suggestedTarget = target
            if phone.local?.isLive != true { routingError = .targetUnavailable }
            return
        }
        guard CaptureDeviceRules.canDispatch(self) else {
            routingError = .contextRequired
            return
        }
        suggestedTarget = target
        if DispatchOrder(self, target: target, host: host) == nil { routingError = .targetUnavailable }
    }
}

/// 免打扰直接建任务的参数，规则同 agent `capture.rs::ExternalPolicy`。
public struct SilentTask: Equatable, Sendable {
    public static let method = "daemon.task.create"

    public let saveDir: String
    public let params: JSONValue

    init?(_ request: CaptureRequest, host: HostProjection) {
        guard !request.isAmbiguous, request.torrents.isEmpty, request.links.count == 1 else { return nil }
        // 显式目录只在来源明确要求自动开始、且已确认可写时直接采用。
        guard request.saveDir == nil || (request.autoStart == true && request.saveDirState == .ready) else { return nil }
        let isFixed = request.autoStart == true
        var directory = request.saveDir ?? ""
        if directory.isEmpty, !isFixed, host.bool("download.remember_last_save_dir", default: false) {
            directory = host.string("download.last_save_dir").trimmingCharacters(in: .whitespaces)
        }
        if directory.isEmpty { directory = (host.config["default_save_dir"] ?? "").trimmingCharacters(in: .whitespaces) }
        guard !directory.isEmpty else { return nil }
        saveDir = directory

        let link = request.links[0]
        let segments = host.config["default_segments"].flatMap { Int32($0.trimmingCharacters(in: .whitespaces)) } ?? 0
        var fields: [String: JSONValue] = [
            "request": [
                "url": .string(link.url),
                "fileName": .string(link.fileName ?? ""),
                "saveDir": .string(directory),
                "segments": .int(Int64(segments)),
                "queueId": .string(host.defaultQueueId),
                "cookies": .string(request.cookies ?? ""),
                "referrer": .string(request.referer ?? ""),
                "headers": .object(request.headers.mapValues(JSONValue.string)),
            ],
            // 跳过 BT 文件、画质等二次选择。
            "unattended": .bool(host.bool("download.silent_skip_selection", default: false)),
            // 文件名只是来源的建议，解析器可以替换。
            "nameIsHint": .bool(link.fileName != nil),
        ]
        // 由 Rust 按分类规则改写保存目录；字段本身不会发给主机。
        if !isFixed, host.bool("download.silent_auto_category", default: true) {
            fields["_offeredSaveDir"] = .string(directory)
        }
        params = .object(fields)
    }
}

/// 下发到另一台设备：局域网设备直连，云账号设备经 FluxCloud。只带链接与建议文件名，保存到它自己的默认目录。
public struct DispatchOrder: Equatable, Sendable {
    public let target: String
    public let method: String
    public let params: JSONValue

    /// 主机没连上，或设备不在它的列表里 → nil（规则同 agent `routing.rs::available`）。
    init?(_ request: CaptureRequest, target: String, host: HostProjection) {
        guard host.isLive, let link = request.links.first, let separator = target.firstIndex(of: ":") else { return nil }
        let id = String(target[target.index(after: separator)...])
        var fields: [String: JSONValue] = ["url": .string(link.url)]
        if let fileName = link.fileName {
            fields["fileName"] = .string(fileName)
            fields["nameIsHint"] = true
        }
        switch target[..<separator] {
        case "link":
            guard host.linkDevices.contains(where: { $0.id == id }) else { return nil }
            method = "agent.link.dispatch"
            fields["fingerprint"] = .string(id)
        case "cloud":
            guard host.cloudDevices.contains(where: { $0.id == id && !$0.isCurrent }) else { return nil }
            method = "agent.remote.dispatch"
            fields["toDevice"] = .string(id)
        default:
            return nil
        }
        self.target = target
        params = .object(fields)
    }
}

/// 免打扰请求失败后，能否断定主机没有收到它。不能断定时不得让用户重发。
///
/// 核心标明没有送达的一律算断定；其余规则同 Android `CaptureDelivery`。
public enum CaptureDelivery {
    private static let dispatchUncertain = "dispatchDeliveryUncertain"
    private static let replyLost = "rpcReplyLost"

    /// 核心已经把说不准的下发归好类；没有原因的 `cancelled` 是主机处理到一半放弃，同样说不准。
    public static func isDispatchUncertain(_ failure: BridgeFailure) -> Bool {
        if failure.detail?.isUndelivered == true { return false }
        return switch failure.detail?.reason {
        case dispatchUncertain, replyLost: true
        case nil: failure.code == .cancelled
        default: false
        }
    }

    /// 建任务的回执丢失时，远端主机只报告连接断开，没有别的原因。
    public static func isCreateUncertain(_ failure: BridgeFailure, isRemote: Bool) -> Bool {
        if failure.detail?.isUndelivered == true { return false }
        return switch failure.detail?.reason {
        case replyLost: true
        case nil:
            switch failure.code {
            case .cancelled, .timeout: true
            case .unavailable: isRemote
            default: false
            }
        default: false
        }
    }

    /// 提交种子时，核心能区分请求没有发出与回执丢失，只有后者说不准。
    public static func isUploadUncertain(_ failure: BridgeFailure) -> Bool { failure.detail?.reason == replyLost }
}

/// 来源指定的本机保存目录能否直接使用。路径都要先解析符号链接并去掉 `..`。
public enum CaptureSaveDir {
    /// `ready` 只表示位置可信，能否写入还要试过才知道。
    ///
    /// - Parameters:
    ///   - container: 应用的文稿目录；沙盒内只有这里能存用户文件。
    ///   - trusted: 用户用过的目录，见 `HostProjection.usedSaveDirs`。
    public static func state(_ path: String, container: String, trusted: [String]) -> CaptureRequest.SaveDirState {
        guard isInside(path, container) else { return .unwritable }
        return trusted.contains { isInside($0, container) && isInside(path, $0) } ? .ready : .confirm
    }

    private static func isInside(_ path: String, _ root: String) -> Bool {
        guard path.hasPrefix("/"), root.hasPrefix("/") else { return false }
        let parts = path.split(separator: "/")
        return parts.starts(with: root.split(separator: "/"))
    }
}

extension HostProjection {
    /// 用户用过的目录：主机默认目录、各分类的目录、上次保存目录。
    public var usedSaveDirs: [String] {
        var directories = [config["default_save_dir"] ?? "", string("download.last_save_dir")]
        var categories = preferences["custom_categories"]
        // 旧版把分类存成 JSON 文本；损坏时当作没有分类，只会多一次确认。
        if let text = categories?.stringValue { categories = try? JSONValue(json: Data(text.utf8)) }
        for category in categories?.arrayValue ?? [] {
            if category["isBuiltin"]?.boolValue == true, category["builtinType"]?.stringValue == "all" { continue }
            directories.append(category["saveDir"]?.stringValue ?? "")
        }
        return directories.map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
    }
}

/// 偏好 `download.capture_device_rules`：每行 `扩展名[,扩展名…]=link:<指纹>` 或 `…=cloud:<deviceId>`。
enum CaptureDeviceRules {
    static let preferenceKey = "download.capture_device_rules"

    /// 只看单条 HTTP(S) 链接、且没有指定保存目录的请求；取第一条命中的规则。
    static func target(for request: CaptureRequest, rules: String) -> String? {
        guard !rules.isEmpty, request.saveDir == nil, request.links.count == 1, let source = request.links.first,
              let link = DownloadLink.http(source.url) else { return nil }
        var name = (source.fileName ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if name.isEmpty, let last = link.percentEncodedPath.split(separator: "/", omittingEmptySubsequences: false).last {
            name = last.removingPercentEncoding ?? String(last)
        }
        guard !name.contains(where: { $0 == "/" || $0 == "\\" }), let dot = name.lastIndex(of: "."), dot > name.startIndex,
              let suffix = normalized(name[name.index(after: dot)...]) else { return nil }
        for line in rules.split(whereSeparator: \.isNewline) {
            if let rule = parse(line), rule.suffixes.contains(suffix) { return rule.targetId }
        }
        return nil
    }

    /// 下发只带链接与文件名：带登录信息、来源页或请求头的请求换一台设备下载不了。
    static func canDispatch(_ request: CaptureRequest) -> Bool {
        guard !request.isAmbiguous, !request.hasRequestContext, let source = request.links.first,
              let link = DownloadLink.http(source.url) else { return false }
        return link.user == nil && link.password == nil
    }

    private static func parse(_ line: Substring) -> (suffixes: [String], targetId: String)? {
        let fields = line.split(separator: "=", maxSplits: 1)
        guard fields.count == 2 else { return nil }
        let names = fields[0].split(separator: ",", omittingEmptySubsequences: false).map { part in
            let value = part.trimmingCharacters(in: .whitespacesAndNewlines)
            return normalized(value.hasPrefix(".") ? value.dropFirst() : value[...])
        }
        let suffixes = names.compactMap(\.self)
        let target = fields[1].trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = target.split(separator: ":", omittingEmptySubsequences: false)
        guard suffixes.count == names.count, parts.count == 2, parts[0] == "link" || parts[0] == "cloud", !parts[1].isEmpty,
              parts[1].unicodeScalars.allSatisfy({
                  $0 != "=" && !$0.properties.isWhitespace && $0.properties.generalCategory != .control
              }) else { return nil }
        return (suffixes, target)
    }

    private static func normalized(_ value: Substring) -> String? {
        guard !value.isEmpty, value.utf8.allSatisfy({ (48 ... 57).contains($0) || (65 ... 90).contains($0) || (97 ... 122).contains($0) })
        else { return nil }
        return value.lowercased()
    }
}
