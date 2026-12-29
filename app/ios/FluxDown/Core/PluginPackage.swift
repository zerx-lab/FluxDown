#if FULL_FLAVOR
    import CryptoKit
    import Foundation
    import ShellKit

    /// TSX 交来的一份插件界面包（CONTRACT §3.13 `plugins.stage`）：已校验、已解码，可以直接落盘。
    nonisolated struct PluginPackage: Equatable, Sendable {
        struct File: Equatable, Sendable {
            let path: String
            let data: Data
        }

        /// 单个包解码后的内容上限，同 `daemon.plugin.ui.package`。
        static let maxBytes = 4 * 1024 * 1024

        /// 包里自带也不落盘的文件（不分大小写，与 Android `PluginStore.reserved` 同规则）：能力与应用标识只认外壳的，
        /// 任何一段叫这两个名字都算；`assets/` 下的签名更新配置会让另一份下载来的代码顶替这个包。
        private static func isReserved(path: String) -> Bool {
            let parts = path.utf8.split(separator: UInt8(ascii: "/")).map { String(Substring($0)).lowercased() }
            if parts.contains("app.json") || parts.contains("capabilities.json") { return true }
            return Array(parts.suffix(2)) == ["assets", "nsh-updater.json"]
        }

        let entry: String
        let files: [File]
        /// 旧桌面脚本：随包运行时接在入口内容之后。
        let isGPUI: Bool

        init(_ arguments: CallArguments) throws(BridgeFailure) {
            entry = try arguments.string("entry")
            switch try arguments.optionalString("base") {
            case nil: isGPUI = false
            case "gpui": isGPUI = true
            default: throw .invalid("base is not supported")
            }
            guard let items = arguments["files"]?.arrayValue else { throw .invalid("files must be an array") }

            var files: [File] = []
            files.reserveCapacity(items.count)
            var size = 0
            var hasEntry = false
            for item in items {
                guard let path = item["path"]?.stringValue, Self.isSafe(path: path) else {
                    throw .invalid("a file path is not allowed")
                }
                guard let text = item["data"]?.stringValue else { throw .invalid("file data must be a string") }
                let data: Data
                switch item["encoding"]?.stringValue {
                case "utf8": data = Data(text.utf8)
                case "base64":
                    guard let decoded = Data(base64Encoded: text) else { throw .invalid("a file is not valid base64") }
                    data = decoded
                default: throw .invalid("file encoding is not supported")
                }
                size += data.count
                guard size <= Self.maxBytes else { throw .invalid("the package is too large") }
                if Self.isReserved(path: path) { continue }
                hasEntry = hasEntry || path == entry
                files.append(File(path: path, data: data))
            }
            // 入口在文件表里，所以它的路径也已经校验过。
            guard hasEntry else { throw .invalid("entry is not one of the files") }
            self.files = files
        }

        /// 相对路径，`/` 分隔：没有空段（含开头的 `/`）、`.`、`..`，没有反斜杠、冒号与 NUL。
        /// 按字节看：`/` 后面跟着组合字符时，按字符切分会漏掉它，文件系统不会。
        static func isSafe(path: String) -> Bool {
            let bytes = path.utf8
            if bytes.contains(where: { $0 == UInt8(ascii: "\\") || $0 == UInt8(ascii: ":") || $0 == 0 }) { return false }
            return bytes.split(separator: UInt8(ascii: "/"), omittingEmptySubsequences: false).allSatisfy { part in
                !part.isEmpty && !part.elementsEqual(".".utf8) && !part.elementsEqual("..".utf8)
            }
        }
    }

    /// `key` 与 `scope` 在磁盘上的目录：逐段哈希，不把它们直接当路径。
    /// 「key 以 `scope + "/"` 开头」因此就是「包目录在 scope 的目录里面」，`a@b` 与 `a@bc` 各是各的。
    nonisolated enum PluginLayout {
        /// scope 名下的目录（相对根目录）。空串没有归属，返回 nil。
        static func directory(scope: String) -> String? {
            scope.isEmpty ? nil : join(segments(scope).map { name("g", $0) })
        }

        /// 一个 key 的包目录（相对根目录）。
        static func directory(key: String) -> String {
            let parts = segments(key)
            var names = parts.dropLast().map { name("g", $0) }
            // 末段换一个前缀：包目录不会同时是别的 key 的分组目录。
            if let last = parts.last { names.append(name("k", last)) }
            return join(names)
        }

        /// 同一插件视图各版本共用的目录：key 的前三段，同一目录里只留最新一份包。不足四段的 key 没有。
        static func family(key: String) -> String? {
            let parts = segments(key)
            return parts.count > 3 ? join(parts.prefix(3).map { name("g", $0) }) : nil
        }

        /// `directory` 返回的目录名是不是一份包。
        static func isPackage(directoryName: String) -> Bool { directoryName.hasPrefix("k") }

        private static func segments(_ text: String) -> [Substring.UTF8View] {
            text.utf8.split(separator: UInt8(ascii: "/"), omittingEmptySubsequences: false)
        }

        private static func name(_ prefix: String, _ segment: Substring.UTF8View) -> String {
            SHA256.hash(data: Data(segment)).prefix(16).reduce(into: prefix) { name, byte in
                if byte < 16 { name += "0" }
                name += String(byte, radix: 16)
            }
        }

        private static func join(_ names: [String]) -> String { names.joined(separator: "/") }
    }

    /// 插件界面的能力授权（CONTRACT §3.13）。
    nonisolated enum PluginCapabilities {
        private static let flags = ["audio", "clipboard", "picker", "homeDir"]

        /// 只留契约列出的键，`host` 固定；类型不对的值丢掉。文本不是 JSON 对象时整个拒绝。
        ///
        /// - Returns: `grantCapabilities` 与 `capabilities.json` 用的 JSON 文本。
        static func filtered(_ text: String) throws(BridgeFailure) -> String {
            let requested: [String: JSONValue]
            do {
                guard let object = try JSONValue(json: Data(text.utf8)).objectValue else {
                    throw BridgeFailure.invalid("capabilities must be an object")
                }
                requested = object
            } catch {
                throw .invalid("capabilities must be a JSON object")
            }

            var granted: [String: JSONValue] = ["host": ["fluxdown.*", "portable.*"]]
            if let hosts = strings(requested["network"]?["hosts"]) { granted["network"] = ["hosts": hosts] }
            if let openURL = requested["openUrl"] {
                if openURL.boolValue != nil {
                    granted["openUrl"] = openURL
                } else if let schemes = strings(openURL["schemes"]) {
                    granted["openUrl"] = ["schemes": schemes]
                }
            }
            for key in flags {
                if let value = requested[key], value.boolValue != nil { granted[key] = value }
            }
            do {
                return try JSONValue.object(granted).jsonText()
            } catch {
                throw BridgeFailure(.internal, "cannot encode the capabilities")
            }
        }

        /// 混入别的类型时整项不给，与 Android 相同。
        private static func strings(_ value: JSONValue?) -> JSONValue? {
            guard let items = value?.arrayValue, items.allSatisfy({ $0.stringValue != nil }) else { return nil }
            return .array(items)
        }
    }
#endif
