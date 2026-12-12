import FluxDomain
import Foundation

nonisolated struct CaptureDeviceRule {
    static let preferenceKey = "download.capture_device_rules"

    let suffix: String
    let targetId: String

    var wireLine: String { "\(suffix)=\(targetId)" }

    static func normalizeSuffix(_ input: String) -> String? {
        let parts = input.split(separator: ",", omittingEmptySubsequences: false).map {
            let value = $0.trimmingCharacters(in: .whitespacesAndNewlines)
            return normalizedExtension(value.hasPrefix(".") ? value.dropFirst() : value[...])
        }
        let valid = parts.compactMap { $0 }
        return valid.count == parts.count && !valid.isEmpty ? valid.joined(separator: ",") : nil
    }

    static func parseLine(_ line: Substring) -> Self? {
        let fields = line.split(separator: "=", maxSplits: 1)
        guard fields.count == 2, let suffix = normalizeSuffix(String(fields[0])) else { return nil }
        let target = fields[1].trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = target.split(separator: ":", omittingEmptySubsequences: false)
        guard parts.count == 2, parts[0] == "link" || parts[0] == "cloud", !parts[1].isEmpty,
              !parts[1].unicodeScalars.contains(where: {
                  $0 == "=" || $0.properties.isWhitespace || $0.properties.generalCategory == .control
              }) else { return nil }
        return Self(suffix: suffix, targetId: target)
    }

    static func normalizedExtension(_ value: Substring) -> String? {
        guard !value.isEmpty, value.utf8.allSatisfy({ (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) }) else { return nil }
        return value.lowercased()
    }
}

nonisolated enum CaptureRoutingIssue: Hashable {
    case contextRequired, dispatchFailed

    var messageKey: String {
        switch self {
        case .contextRequired: "captureRoutingContextRequired"
        case .dispatchFailed: "captureRoutingDispatchFailed"
        }
    }
}

nonisolated struct ExternalCapture: Hashable {
    let link: String
    let sourceURLs: [String]
    var fileName = ""
    var saveDir = ""
    var cookies = ""
    var referrer = ""
    var headers: [String: String] = [:]
    var autoStart: Bool?
    var unsupported = false
    var targetId: String?
    var routingIssue: CaptureRoutingIssue?

    init(_ url: URL) {
        var components = URLComponents(url: url, resolvingAgainstBaseURL: false)
        let query: [URLQueryItem]
        let isEnvelope = url.scheme?.lowercased() == "fluxdown"
        if isEnvelope, let encoded = components?.percentEncodedQuery {
            // Form encoding represents spaces with `+`; a literal plus is `%2B`.
            components?.percentEncodedQuery = encoded.replacingOccurrences(of: "+", with: "%20")
            query = components?.queryItems ?? []
        } else {
            query = []
        }
        let nestedURL = query.first(where: { $0.name == "url" })?.value
        link = nestedURL ?? url.absoluteString
        if isEnvelope {
            unsupported = components?.host?.lowercased() != "download"
                || components?.user != nil || components?.password != nil || components?.port != nil
                || (components?.path != "" && components?.path != "/") || components?.fragment != nil
                || nestedURL == nil
        }
        if isEnvelope, link.contains(where: \.isNewline) {
            // The legacy url field may hold a newline-separated list of complete HTTP URLs.
            // Do not run it through the lenient editor parser, which can truncate URLs or ignore lines.
            sourceURLs = link.split(whereSeparator: \.isNewline)
                .map { $0.trimmingCharacters(in: .whitespaces) }
                .filter { !$0.isEmpty }
            if sourceURLs.isEmpty || !sourceURLs.allSatisfy({ Self.http($0) != nil }) { unsupported = true }
        } else {
            sourceURLs = [link]
            let parsed = parseEntries(link)
            if parsed.count != 1 || parsed.first?.url != link { unsupported = true }
        }
        var seen = Set<String>()
        for field in query {
            let name = field.name == "dir" ? "saveDir" : field.name
            if !seen.insert(name).inserted { unsupported = true }
            let value = field.value ?? ""
            switch field.name {
            case "url": break
            case "filename": fileName = value
            case "dir", "saveDir": saveDir = value
            case "cookies": cookies = value
            case "referrer": referrer = value
            case "autoStart":
                if value != "0" && value != "1" { unsupported = true }
                autoStart = value == "1"
            case "headers":
                if !value.isEmpty {
                    if let decoded = try? JSONDecoder().decode([String: String].self, from: Data(value.utf8)),
                       Set(decoded.keys.map { $0.lowercased() }).count == decoded.count {
                        headers = decoded
                    } else { unsupported = true }
                }
            default: unsupported = true
            }
        }
        let hasRequestContext = !cookies.isEmpty || !referrer.isEmpty || !headers.isEmpty
        if sourceURLs.count > 1 {
            // A single filename or authentication context cannot be attributed to every source in the list.
            if !fileName.isEmpty || hasRequestContext { unsupported = true }
        } else if hasRequestContext, sourceURLs.first.flatMap(Self.http) == nil {
            unsupported = true
        }
    }

    private static func http(_ url: String) -> URLComponents? {
        guard !url.contains(where: \.isWhitespace), !url.contains("\\"),
              !url.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains),
              let parts = URLComponents(string: url),
              let scheme = parts.scheme?.lowercased(), scheme == "http" || scheme == "https",
              parts.host?.isEmpty == false else { return nil }
        return parts
    }

    var canDispatchManually: Bool {
        guard !unsupported, saveDir.isEmpty, cookies.isEmpty, referrer.isEmpty, headers.isEmpty else { return false }
        return sourceURLs.allSatisfy { url in
            switch protocolOf(url) {
            case .http, .hls:
                guard let parts = Self.http(url) else { return false }
                return parts.user == nil && parts.password == nil
            case .ftp:
                guard let parts = URLComponents(string: url), parts.host?.isEmpty == false else { return false }
                return parts.user == nil && parts.password == nil
            case .bt, .ed2k:
                return P2PLink.supportsSubmission
            case .plugin:
                return false
            }
        }
    }

    func plan(in state: HostState) -> (capture: Self, attemptSilent: Bool)? {
        guard let prefs = state.preferencesSnapshot else { return nil }
        var capture = self
        if let rule = route(prefs.string(CaptureDeviceRule.preferenceKey, default: "")) {
            if canDispatchManually {
                capture.targetId = rule
            } else {
                capture.routingIssue = .contextRequired
            }
        }
        let attemptSilent = capture.targetId != nil && state.connection == .live && autoStart != false
            && prefs.bool("download.silent_download", default: false)
        return (capture, attemptSilent)
    }

    func route(_ wire: String) -> String? {
        guard !wire.isEmpty, saveDir.isEmpty, sourceURLs.count == 1,
              let http = Self.http(sourceURLs[0]) else { return nil }
        var name = fileName.trimmingCharacters(in: .whitespacesAndNewlines)
        if name.isEmpty, let path = http.percentEncodedPath.split(separator: "/", omittingEmptySubsequences: false).last {
            name = path.removingPercentEncoding ?? String(path)
        }
        guard !name.contains("/"), !name.contains("\\"), let dot = name.lastIndex(of: "."), dot > name.startIndex,
              let ext = CaptureDeviceRule.normalizedExtension(name[name.index(after: dot)...]) else { return nil }
        for line in wire.split(whereSeparator: \.isNewline) {
            if let rule = CaptureDeviceRule.parseLine(line), rule.suffix.split(separator: ",").contains(Substring(ext)) {
                return rule.targetId
            }
        }
        return nil
    }
}

struct PendingExternalCapture {
    let sessionGeneration: UInt64
    var capture: ExternalCapture
    var needsConfirmation = false
    // Bound the burst from the first arrival, so continued opens cannot starve presentation.
    let confirmAfter: ContinuousClock.Instant = .now.advanced(by: .seconds(1))

    func confirmation(
        followedBy pending: ArraySlice<Self>,
        in state: HostState,
        now: ContinuousClock.Instant = .now,
        willDispatch: ((capture: ExternalCapture, attemptSilent: Bool)) -> Bool
    ) -> CaptureConfirmation? {
        guard needsConfirmation, now >= confirmAfter else { return nil }
        var group = CaptureConfirmation(capture, sessionGeneration: sessionGeneration)
        for next in pending {
            guard next.sessionGeneration == sessionGeneration else { break }
            let item: ExternalCapture
            if next.needsConfirmation {
                item = next.capture
            } else {
                guard let plan = next.capture.plan(in: state), !willDispatch(plan) else { break }
                item = plan.capture
            }
            guard group.append(item, sessionGeneration: next.sessionGeneration) else { break }
        }
        return group
    }
}

/// A confirmation only groups queued captures that can share form-wide options. Source-specific
/// names and HTTP context remain attached to their exact URLs, not to the order of editable rows.
nonisolated struct CaptureConfirmation: Hashable {
    let sessionGeneration: UInt64
    private(set) var captures: [ExternalCapture]

    init(_ capture: ExternalCapture, sessionGeneration: UInt64) {
        self.sessionGeneration = sessionGeneration
        captures = [capture]
    }

    var targetId: String? { captures[0].targetId }
    var routingIssue: CaptureRoutingIssue? { captures[0].routingIssue }
    var saveDir: String { captures[0].saveDir }
    var unsupported: Bool { captures[0].unsupported }

    var prefill: String {
        if unsupported { return captures[0].link }
        return captures.lazy.flatMap(\.sourceURLs).joined(separator: "\n")
    }

    mutating func append(_ next: ExternalCapture, sessionGeneration: UInt64) -> Bool {
        guard self.sessionGeneration == sessionGeneration, !unsupported, !next.unsupported,
              targetId == next.targetId, routingIssue == next.routingIssue, saveDir == next.saveDir else { return false }
        // In store builds a standalone P2P capture cannot submit; it must not block queued HTTP downloads.
        guard P2PLink.supportsSubmission
            || (!captures[0].sourceURLs.contains(where: P2PLink.isP2P)
                && !next.sourceURLs.contains(where: P2PLink.isP2P)) else { return false }
        // A repeated source in a separate order can have different context; the editor deduplicates by URL.
        let nextURLs = Set(next.sourceURLs)
        guard !captures.contains(where: { $0.sourceURLs.contains(where: nextURLs.contains) }) else { return false }
        captures.append(next)
        return true
    }
}
