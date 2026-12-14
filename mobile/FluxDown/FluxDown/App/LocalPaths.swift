import Foundation

/// 本机主机的目录约定。
///
/// - 引擎数据（DB、agent 状态）：`Library/Application Support/fluxdown`，不对用户可见、随 iCloud 备份排除。
/// - 默认保存目录：`Documents/`，配合 Info.plist `UIFileSharingEnabled` 出现在「文件」App 的
///   「我的 iPhone › FluxDown」。
///
/// 本机引擎和 agent 启动时按 dataDirectory 确定当前容器，在首个快照前迁移 Documents 路径。
enum LocalPaths {
    static var documents: URL {
        FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
    }

    static var dataDirectory: URL {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("fluxdown", isDirectory: true)
    }

    /// 创建目录并把引擎数据目录排除出 iCloud 备份（下载数据库可重建，不应占用户备份配额）。
    static func prepare() throws {
        let fm = FileManager.default
        try fm.createDirectory(at: documents, withIntermediateDirectories: true)
        var data = dataDirectory
        try fm.createDirectory(at: data, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try data.setResourceValues(values)
    }

    /// 已完成任务的本机文件 URL。
    static func fileURL(saveDir: String, fileName: String) -> URL {
        URL(fileURLWithPath: saveDir, isDirectory: true).appendingPathComponent(fileName)
    }

    /// 「文件」App 中显示目录：`shareddocuments://` 打开 App 自己 Documents 下的路径。
    static func filesAppURL(forDirectory path: String) -> URL? {
        let encoded = path.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? path
        return URL(string: "shareddocuments://" + encoded)
    }
}
