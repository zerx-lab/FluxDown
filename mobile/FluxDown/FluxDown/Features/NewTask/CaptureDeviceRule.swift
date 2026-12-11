import FluxDomain
import Foundation

nonisolated struct CaptureDeviceRule {
    static let preferenceKey = "download.capture_device_rules"

    let suffix: String
    let targetId: String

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

    static func parse(_ wire: String) -> [Self] { wire.split(whereSeparator: \.isNewline).compactMap(parseLine) }

    static func serialize(_ rules: [Self]) -> String {
        rules.map { "\($0.suffix)=\($0.targetId)" }.joined(separator: "\n")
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
        // The captured source is a single URL, not an aria2 batch or a fragment of one.
        let parsed = parseEntries(link)
        if parsed.count != 1 || parsed.first?.url != link { unsupported = true }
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
        if !cookies.isEmpty || !referrer.isEmpty || !headers.isEmpty {
            if http == nil { unsupported = true }
        }
    }

    private var http: URLComponents? {
        guard !link.contains(where: \.isWhitespace), !link.contains("\\"),
              let parts = URLComponents(string: link),
              let scheme = parts.scheme?.lowercased(), scheme == "http" || scheme == "https",
              parts.host?.isEmpty == false else { return nil }
        return parts
    }

    var portable: Bool {
        guard let parts = http else { return false }
        return parts.user == nil && parts.password == nil && cookies.isEmpty && referrer.isEmpty
            && headers.isEmpty && !unsupported && saveDir.isEmpty
    }

    func plan(in state: HostState) -> (capture: Self, attemptSilent: Bool)? {
        guard let prefs = state.preferencesSnapshot else { return nil }
        var capture = self
        if let rule = route(prefs.string(CaptureDeviceRule.preferenceKey, default: "")) {
            if portable {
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
        guard !wire.isEmpty, saveDir.isEmpty, http != nil else { return nil }
        var name = fileName.trimmingCharacters(in: .whitespacesAndNewlines)
        if name.isEmpty {
            guard let scheme = link.range(of: "://") else { return nil }
            let tail = link[scheme.upperBound...]
            let end = tail.firstIndex(where: { $0 == "?" || $0 == "#" }) ?? tail.endIndex
            guard let slash = tail[..<end].lastIndex(of: "/") else { return nil }
            let path = tail[tail.index(after: slash)..<end]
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
