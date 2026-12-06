import Foundation

nonisolated struct ExternalCapture: Hashable {
    static let preferenceKey = "download.capture_device_rules"

    let link: String
    var fileName = ""
    var saveDir = ""
    var cookies = ""
    var referrer = ""
    var headers: [String: String] = [:]
    var autoStart: Bool?
    var unsupported = false
    var targetId: String?

    init(_ url: URL) {
        let query = url.scheme?.lowercased() == "fluxdown"
            ? URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? [] : []
        let nestedURL = query.first(where: { $0.name == "url" })?.value
        link = nestedURL.flatMap { $0.isEmpty ? nil : $0 } ?? url.absoluteString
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
            case "autoStart": autoStart = value == "1"
            case "headers":
                if !value.isEmpty {
                    if let data = value.data(using: .utf8),
                       let decoded = try? JSONDecoder().decode([String: String].self, from: data) {
                        headers = decoded
                    } else { unsupported = true }
                }
            default: unsupported = true
            }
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
            let pair = line.split(separator: "=", maxSplits: 1)
            guard pair.count == 2 else { continue }
            let raw = pair[0].trimmingCharacters(in: .whitespacesAndNewlines)
            guard Self.suffix(raw.hasPrefix(".") ? raw.dropFirst() : raw[...]) == ext else { continue }
            let target = pair[1].trimmingCharacters(in: .whitespacesAndNewlines)
            let parts = target.split(separator: ":", omittingEmptySubsequences: false)
            if parts.count == 2, parts[0] == "link" || parts[0] == "cloud", !parts[1].isEmpty,
               !parts[1].unicodeScalars.contains(where: { $0 == "=" || $0.properties.isWhitespace || $0.properties.generalCategory == .control }) {
                return target
            }
        }
        return nil
    }

    private static func suffix(_ value: Substring) -> String? {
        guard !value.isEmpty, value.utf8.allSatisfy({ (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) }) else { return nil }
        return value.lowercased()
    }
}
