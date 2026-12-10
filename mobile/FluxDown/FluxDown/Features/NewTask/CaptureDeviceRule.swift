import Foundation
import FluxDomain

nonisolated enum CaptureRoutingSource {
    case waiting
    case unavailable
    case snapshot(HostState)

    init(sourceHostID: String, currentHostID: String, state: HostState) {
        guard sourceHostID == currentHostID else {
            self = .unavailable
            return
        }
        switch state.connection {
        case .connecting:
            self = .waiting
        case .stale where state.info == nil:
            self = .waiting
        case .failed where state.info == nil:
            self = .unavailable
        default:
            self = .snapshot(state)
        }
    }
}

nonisolated struct ExternalCapture: Hashable {
    static let preferenceKey = "download.capture_device_rules"

    let link: String
    var fileName = ""
    var saveDir = ""
    var cookies = ""
    var referrer = ""
    var headers: [String: String] = [:]
    var autoStart: Bool?
    private(set) var unsupported = false
    private var hasUnrecognizedFields = false
    private var ignoresUnrecognizedFieldsForReview = false
    var targetId: String?
    var requiresTargetChoice = false

    private init(link: String) {
        self.link = link
    }

    static func parse(_ url: URL) -> [ExternalCapture]? {
        guard url.scheme?.lowercased() == "fluxdown" else {
            return [ExternalCapture(link: url.absoluteString)]
        }
        guard let parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
              parts.host?.lowercased() == "download", parts.user == nil, parts.port == nil,
              parts.path.isEmpty || parts.path == "/",
              let query = parts.percentEncodedQueryItems,
              let encodedURL = query.first(where: { decodeFormField($0.name) == "url" })?.value,
              let nestedURL = decodeFormField(encodedURL) else { return nil }
        let links = nestedURL.split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        guard let first = links.first, links.allSatisfy({ !$0.contains(where: \.isWhitespace) }) else { return nil }

        var capture = ExternalCapture(link: first)
        var seen = Set<String>()
        for field in query {
            guard let fieldName = decodeFormField(field.name),
                  let value = decodeFormField(field.value ?? "") else {
                capture.unsupported = true
                continue
            }
            let name = fieldName == "dir" ? "saveDir" : fieldName
            let duplicate = !seen.insert(name).inserted
            switch name {
            case "url": break
            case "filename": capture.fileName = value
            case "saveDir": capture.saveDir = value
            case "cookies": capture.cookies = value
            case "referrer": capture.referrer = value
            case "autoStart": capture.autoStart = value == "1"
            case "headers":
                if !value.isEmpty {
                    if let decoded = try? JSONDecoder().decode([String: String].self, from: Data(value.utf8)) {
                        capture.headers = decoded
                    } else { capture.unsupported = true }
                }
            default:
                switch name.lowercased() {
                case "action", "method", "body", "audiourl", "audio_url":
                    capture.unsupported = true
                default:
                    capture.hasUnrecognizedFields = true
                }
                continue
            }
            if duplicate { capture.unsupported = true }
        }

        guard links.count > 1 else { return [capture] }
        // Metadata describes the first link only. Never split a request whose context we
        // cannot interpret into independently submittable links.
        guard !capture.unsupported, !capture.hasUnrecognizedFields,
              links.allSatisfy({ parseEntries($0).first?.url == $0 }) else { return nil }
        return [capture] + links.dropFirst().map { ExternalCapture(link: $0) }
    }

    private static func decodeFormField(_ encoded: String) -> String? {
        encoded.replacingOccurrences(of: "+", with: " ").removingPercentEncoding
    }

    var requiresContextReview: Bool { unsupported || (hasUnrecognizedFields && !ignoresUnrecognizedFieldsForReview) }

    /// An offline cloud device can receive queued work; an unknown or offline direct peer cannot be auto-selected.
    func automaticTarget(_ target: DispatchTarget?, silent: Bool) -> DispatchTarget? {
        guard portable, silent, autoStart != false, let target, let online = target.online,
              online || !target.routesViaLink else { return nil }
        return target
    }

    mutating func applyRule(_ rule: String?, target: DispatchTarget?) {
        targetId = rule
        requiresTargetChoice = rule != nil && target == nil
    }

    func confirmationPayload(ruleMatched: Bool) -> ExternalCapture {
        if ruleMatched { return self }
        // Unrecognized metadata was ignored before suffix routing. Request-changing fields
        // that cannot be replayed still need review, even when no rule matches.
        var capture = self
        capture.ignoresUnrecognizedFieldsForReview = true
        return capture
    }

    nonisolated struct ConfirmationGroup: Equatable {
        let targetId: String?
    }

    var confirmationGroup: ConfirmationGroup? {
        guard !requiresTargetChoice, fileName.isEmpty, autoStart == nil,
              !hasUnrecognizedFields, canDispatchManually else { return nil }
        return ConfirmationGroup(targetId: targetId)
    }

    private var http: URLComponents? {
        guard !link.contains(where: \.isWhitespace), !link.contains("\\"),
              let parts = URLComponents(string: link),
              let scheme = parts.scheme?.lowercased(), scheme == "http" || scheme == "https",
              parts.host?.isEmpty == false else { return nil }
        return parts
    }

    private var hasPortableContext: Bool {
        cookies.isEmpty && referrer.isEmpty && headers.isEmpty && !requiresContextReview && saveDir.isEmpty
    }

    var portable: Bool {
        guard let parts = http else { return false }
        return parts.user == nil && parts.password == nil && hasPortableContext
    }

    var canDispatchManually: Bool {
        if portable { return true }
        guard hasPortableContext, !hasUnrecognizedFields, targetId == nil,
              !link.contains(where: \.isWhitespace) else { return false }
        if !link.contains("\\"), let parts = URLComponents(string: link),
           parts.scheme?.lowercased() == "ftp", parts.host?.isEmpty == false,
           parts.user == nil, parts.password == nil {
            return true
        }
        let prefix: String.CompareOptions = [.anchored, .caseInsensitive]
        return link.range(of: "magnet:?", options: prefix) != nil
            || link.range(of: "ed2k://|", options: prefix) != nil
            || link.range(of: "ed2k://%7C", options: prefix) != nil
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
              let ext = Self.suffix(name[name.index(after: dot)...]) else { return nil }
        for line in wire.split(whereSeparator: \.isNewline) {
            if let rule = Self.parseRule(line), rule.suffix == ext { return rule.target }
        }
        return nil
    }

    static func invalidRuleLine(in wire: String) -> Int? {
        for (index, line) in wire.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).enumerated() {
            if !line.allSatisfy(\.isWhitespace), parseRule(line) == nil { return index + 1 }
        }
        return nil
    }

    private static func parseRule(_ line: Substring) -> (suffix: String, target: String)? {
        let pair = line.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
        guard pair.count == 2 else { return nil }
        let raw = pair[0].trimmingCharacters(in: .whitespacesAndNewlines)
        guard let ext = suffix(raw.hasPrefix(".") ? raw.dropFirst() : raw[...]) else { return nil }
        let target = pair[1].trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = target.split(separator: ":", omittingEmptySubsequences: false)
        guard parts.count == 2, parts[0] == "link" || parts[0] == "cloud", !parts[1].isEmpty,
              !parts[1].unicodeScalars.contains(where: { $0 == "=" || $0.properties.isWhitespace || $0.properties.generalCategory == .control })
        else { return nil }
        return (ext, target)
    }

    private static func suffix(_ value: Substring) -> String? {
        guard !value.isEmpty, value.utf8.allSatisfy({ (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) }) else { return nil }
        return value.lowercased()
    }
}
