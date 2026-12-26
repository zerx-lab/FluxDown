import Foundation

/// 本机引擎的目录。位置与旧版相同，覆盖安装后任务与文件都在。
///
/// 重装或迁移后容器路径会变，任务里的文稿路径由引擎启动时按 `data` 换算。
enum LocalPaths {
    /// 默认保存目录，出现在「文件」应用的「我的 iPhone › FluxDown」。
    nonisolated static var documents: URL { directory(.documentDirectory) }

    /// 引擎数据库与 agent 状态。
    nonisolated static var data: URL {
        directory(.applicationSupportDirectory).appendingPathComponent("fluxdown", isDirectory: true)
    }

    /// 建好目录，并把引擎数据排除出 iCloud 备份：下载记录可以重建，不占用户的备份空间。
    nonisolated static func prepare() throws {
        let files = FileManager.default
        try files.createDirectory(at: documents, withIntermediateDirectories: true)
        var data = data
        try files.createDirectory(at: data, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try data.setResourceValues(values)
    }

    private nonisolated static func directory(_ kind: FileManager.SearchPathDirectory) -> URL {
        FileManager.default.urls(for: kind, in: .userDomainMask)[0]
    }
}
