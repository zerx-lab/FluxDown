#if FULL_FLAVOR
    import Foundation
    import ShellKit
    import os

    /// `plugins.*`（CONTRACT §3.13）。落盘的规则在 `Core/PluginPackage.swift`。
    final class PluginDomain: ShellDomain {
        private let shell: Shell

        init(_ shell: Shell) { self.shell = shell }

        func register(_ calls: CallTable) {
            calls.on(.pluginsStage) { request in
                try await PluginStore.shared.stage(request.arguments)
                return .null
            }
            calls.on(.pluginsStaged) { request in
                ["staged": .bool(await PluginStore.shared.isStaged(try request.arguments.string("key")))]
            }
            calls.on(.pluginsForget) { [shell] request in
                let scopes = try request.arguments.strings("scopes")
                // 引擎关闭时会写回存储，所以先停掉还开着的界面再删。
                for interface in shell.interfaces.all { await interface.removePlugins(scopes: scopes) }
                try await PluginStore.shared.forget(scopes: scopes)
                return .null
            }
        }
    }

    /// 插件界面在磁盘上的东西：落盘的包与下载的图片在缓存目录，界面存储在 Application Support（不进备份）。
    /// 一个 actor：读写不占主线程，落盘、删除与载入前的准备不交叠。
    actor PluginStore {
        static let shared = PluginStore()

        /// 一个界面载入时要用的东西。界面没了交回 `close`。
        struct Launch: Sendable {
            let bundle: URL
            /// 过滤后的能力授权。
            let capabilities: String
            let storage: URL
            /// 下载的图片放哪里；nil = 不缓存。
            let imageCache: URL?
            /// 占用中的包目录；随包运行时为 nil。
            fileprivate let package: String?
        }

        private let caches = URL.cachesDirectory.appending(path: "nsh-plugins", directoryHint: .isDirectory)
        private let support = URL.applicationSupportDirectory.appending(path: "nsh-plugins", directoryHint: .isDirectory)
        private var packages: URL { caches.appending(path: "packages", directoryHint: .isDirectory) }
        private var images: URL { caches.appending(path: "images", directoryHint: .isDirectory) }

        /// 正在显示的包目录 → 显示它的界面个数。
        private var shown: [String: Int] = [:]

        // MARK: - 调用

        func stage(_ arguments: CallArguments) throws {
            let key = try arguments.string("key")
            let package = try PluginPackage(arguments)
            // 先在旁边写完整，再整体换上。
            let draft = caches.appending(path: "draft-\(UUID().uuidString)", directoryHint: .isDirectory)
            defer { discard(draft) }
            let root = draft.appending(path: "files", directoryHint: .isDirectory)
            for file in package.files {
                let url = root.appending(path: file.path, directoryHint: .notDirectory)
                try createDirectory(url.deletingLastPathComponent())
                try file.data.write(to: url)
            }
            if package.isGPUI { try appendGPUIRuntime(to: root.appending(path: package.entry)) }
            try Data(package.entry.utf8).write(to: draft.appending(path: "entry"))

            let directory = PluginLayout.directory(key: key)
            let target = packages.appending(path: directory, directoryHint: .isDirectory)
            try remove(target)
            try createDirectory(target.deletingLastPathComponent())
            try FileManager.default.moveItem(at: draft, to: target)

            guard let family = PluginLayout.family(key: key) else { return }
            do {
                try prune(family, keeping: directory)
            } catch {
                // 新包已经就位，旧的留到下次落盘再清。
                ShellLog.app.failure("remove old plugin packages", error)
            }
        }

        func isStaged(_ key: String) -> Bool {
            entry(in: PluginLayout.directory(key: key)) != nil
        }

        func forget(scopes: [String]) throws {
            for scope in scopes {
                guard let directory = PluginLayout.directory(scope: scope) else { continue }
                for root in [packages, images, support] {
                    try remove(root.appending(path: directory, directoryHint: .isDirectory))
                }
            }
        }

        // MARK: - 界面载入

        /// - Parameters:
        ///   - app: `portable`（随包的可移植视图渲染器）或 `stage` 过的 key。
        ///   - scope: 数据归属；空串 = 存储用完即删，图片不缓存。
        ///   - capabilities: TSX 要的能力，按 §3.13 过滤。
        func open(app: String, scope: String, capabilities: String) throws -> Launch {
            let granted = try PluginCapabilities.filtered(capabilities)
            let bundle: URL
            var package: String?
            if app == "portable" {
                bundle = try runtime("portable")
            } else {
                let directory = PluginLayout.directory(key: app)
                guard let entry = entry(in: directory) else {
                    throw BridgeFailure(.notFound, "the plugin package is not staged")
                }
                try Data(granted.utf8).write(
                    to: entry.deletingLastPathComponent().appending(path: "capabilities.json"), options: .atomic
                )
                bundle = entry
                package = directory
            }

            let storage: URL
            var imageCache: URL?
            if let directory = PluginLayout.directory(scope: scope) {
                storage = support.appending(path: directory, directoryHint: .isDirectory)
                try createDirectory(storage)
                var root = support
                var values = URLResourceValues()
                values.isExcludedFromBackup = true
                try root.setResourceValues(values)
                imageCache = images.appending(path: directory, directoryHint: .isDirectory)
            } else {
                storage = URL.temporaryDirectory.appending(
                    path: "nsh-plugin-\(UUID().uuidString)", directoryHint: .isDirectory
                )
                try createDirectory(storage)
            }

            if let package { shown[package, default: 0] += 1 }
            return Launch(
                bundle: bundle, capabilities: granted, storage: storage, imageCache: imageCache, package: package
            )
        }

        func close(_ launch: Launch) {
            if let package = launch.package, let count = shown[package] {
                shown[package] = count > 1 ? count - 1 : nil
            }
            // 有归属的界面缓存图片；没有的用一次性存储。
            if launch.imageCache == nil { discard(launch.storage) }
        }

        // MARK: - 磁盘

        /// 应用资源里随包运行时的入口（`app/scripts/build-ui.ts` 产出）。
        private func runtime(_ name: String) throws -> URL {
            guard let url = Bundle.main.url(forResource: "bundle", withExtension: "js", subdirectory: "nsh/plugins/\(name)")
            else { throw BridgeFailure(.unavailable, "the \(name) plugin runtime is not in the app") }
            return url
        }

        /// 旧桌面脚本：入口内容 + 换行 + 兼容层。
        private func appendGPUIRuntime(to entry: URL) throws {
            var code = try Data(contentsOf: entry)
            code.append(UInt8(ascii: "\n"))
            code.append(try Data(contentsOf: runtime("gpui")))
            try code.write(to: entry)
        }

        /// 落盘完整的包的入口文件；没有落盘或被系统清掉时为 nil。
        private func entry(in directory: String) -> URL? {
            let package = packages.appending(path: directory, directoryHint: .isDirectory)
            guard let name = try? String(contentsOf: package.appending(path: "entry"), encoding: .utf8) else { return nil }
            let entry = package.appending(path: "files/\(name)", directoryHint: .notDirectory)
            return FileManager.default.fileExists(atPath: entry.path(percentEncoded: false)) ? entry : nil
        }

        /// 删掉 `group` 里其他的包和空下来的分组；正在显示的不动。
        private func prune(_ group: String, keeping latest: String) throws {
            let url = packages.appending(path: group, directoryHint: .isDirectory)
            for name in try FileManager.default.contentsOfDirectory(atPath: url.path(percentEncoded: false)) {
                let child = "\(group)/\(name)"
                if PluginLayout.isPackage(directoryName: name) {
                    if child != latest, shown[child] == nil {
                        try remove(packages.appending(path: child, directoryHint: .isDirectory))
                    }
                } else {
                    try prune(child, keeping: latest)
                    let group = packages.appending(path: child, directoryHint: .isDirectory)
                    if try FileManager.default.contentsOfDirectory(atPath: group.path(percentEncoded: false)).isEmpty {
                        try remove(group)
                    }
                }
            }
        }

        private func createDirectory(_ url: URL) throws {
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        }

        /// 本来就没有不算失败。
        private func remove(_ url: URL) throws {
            do {
                try FileManager.default.removeItem(at: url)
            } catch CocoaError.fileNoSuchFile {}
        }

        /// 清理用完的临时内容；失败只记日志。
        private func discard(_ url: URL) {
            do {
                try remove(url)
            } catch {
                ShellLog.app.failure("remove temporary plugin files", error)
            }
        }
    }
#endif
