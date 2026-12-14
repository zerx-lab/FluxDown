import FluxDomain
import Foundation

#if FULL_FLAVOR
// X1 的文件树模型（纯逻辑，镜像 Android core 的 `BtSelection.kt`）。

nonisolated final class BtFolderNode {
    let name: String
    /// `a/b` 形式的完整路径（根为空串）；同时作为折叠状态的 key。
    let path: String
    let depth: Int
    var children: [BtNode] = []
    /// 子树内全部文件下标。
    var indices: [Int32] = []
    /// 子树内文件总大小。
    var size: Int64 = 0
    fileprivate var folders: [String: BtFolderNode] = [:]

    init(name: String, path: String, depth: Int) {
        self.name = name
        self.path = path
        self.depth = depth
    }
}

nonisolated enum BtNode {
    case folder(BtFolderNode)
    case file(name: String, depth: Int, file: BtFile)

    var id: String {
        switch self {
        case let .folder(node): "d:" + node.path
        case let .file(_, _, file): "f:\(file.index)"
        }
    }

    var depth: Int {
        switch self {
        case let .folder(node): node.depth
        case let .file(_, depth, _): depth
        }
    }

    var name: String {
        switch self {
        case let .folder(node): node.name
        case let .file(name, _, _): name
        }
    }

    var size: Int64 {
        switch self {
        case let .folder(node): node.size
        case let .file(_, _, file): file.size
        }
    }
}

/// 不可信元数据：负体积视为 0；聚合超过可表示范围时饱和，不因清单体积溢出崩溃。
private nonisolated func btAddingSize(_ total: Int64, _ size: Int64) -> Int64 {
    let (sum, overflow) = total.addingReportingOverflow(max(size, 0))
    return overflow ? .max : sum
}

/// 目录在前，同级保持种子首次出现顺序；下标始终为种子的原始下标。
nonisolated func buildBtTree(_ files: [BtFile]) -> BtFolderNode {
    let root = BtFolderNode(name: "", path: "", depth: -1)
    for var file in files {
        file.size = max(file.size, 0)
        var parts = file.path.split(separator: "/").map(String.init)
        if parts.isEmpty { parts = [file.path] }
        var current = root
        current.indices.append(file.index)
        current.size = btAddingSize(current.size, file.size)
        for segment in parts.dropLast() {
            let child: BtFolderNode
            if let existing = current.folders[segment] {
                child = existing
            } else {
                child = BtFolderNode(
                    name: segment,
                    path: current.path.isEmpty ? segment : current.path + "/" + segment,
                    depth: current.depth + 1
                )
                current.folders[segment] = child
                current.children.append(.folder(child))
            }
            child.indices.append(file.index)
            child.size = btAddingSize(child.size, file.size)
            current = child
        }
        current.children.append(.file(name: parts[parts.count - 1], depth: current.depth + 1, file: file))
    }
    sortChildren(root)
    return root
}

private nonisolated func sortChildren(_ folder: BtFolderNode) {
    var dirs: [BtFolderNode] = []
    var files: [BtNode] = []
    for child in folder.children {
        switch child {
        case let .folder(node): dirs.append(node)
        case .file: files.append(child)
        }
    }
    folder.children = dirs.map { BtNode.folder($0) } + files
    dirs.forEach(sortChildren)
}

/// 只排传入树的同级节点；目录的下标和大小已经由建树时的文件范围决定。
nonisolated func flattenBtTree(
    _ root: BtFolderNode,
    collapsed: Set<String>,
    sort: BtSelectionSort = BtSelectionSort()
) -> [BtNode] {
    var out: [BtNode] = []
    func walk(_ folder: BtFolderNode) {
        for child in sort.children(folder.children) {
            out.append(child)
            if case let .folder(node) = child, !collapsed.contains(node.path) { walk(node) }
        }
    }
    walk(root)
    return out
}

/// 清单超过 60 项：默认只展开第 1 层（深度 ≥ 1 的目录折叠）。
nonisolated func defaultCollapsedFolders(_ root: BtFolderNode, fileCount: Int) -> Set<String> {
    guard fileCount > 60 else { return [] }
    var set = Set<String>()
    func walk(_ folder: BtFolderNode) {
        for child in folder.children {
            guard case let .folder(node) = child else { continue }
            if node.depth >= 1 { set.insert(node.path) }
            walk(node)
        }
    }
    walk(root)
    return set
}

nonisolated enum BtCheckState: Sendable, Hashable { case off, on, mixed }

nonisolated func btFolderState(_ node: BtFolderNode, selected: Set<Int32>) -> BtCheckState {
    var n = 0
    for i in node.indices where selected.contains(i) { n += 1 }
    if n == 0 { return .off }
    return n == node.indices.count ? .on : .mixed
}

/// 初始选择：默认选择里仍存在的下标；为空则全选。
nonisolated func initialBtSelection(files: [BtFile], defaultIndices: [Int32]) -> Set<Int32> {
    let known = Set(files.map(\.index))
    let preset = Set(defaultIndices).intersection(known)
    return preset.isEmpty ? known : preset
}

nonisolated func btFileName(_ path: String) -> Substring {
    let separator = path.lastIndex { $0 == "/" || $0 == "\\" }
    return path[(separator.map { path.index(after: $0) } ?? path.startIndex)...]
}

nonisolated func btFileExtension(_ path: String) -> String {
    let name = btFileName(path)
    guard let dot = name.lastIndex(of: ".") else { return "" }
    return name[name.index(after: dot)...].lowercased()
}

nonisolated struct BtSelectionFilter {
    var query = ""
    var categoryIDs: Set<String> = []
    var fileExtension = ""
    var minimumSize: Int64 = 0

    var isActive: Bool {
        !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || !categoryIDs.isEmpty || !fileExtension.isEmpty || minimumSize > 0
    }

    func matchingFiles(_ files: [BtFile], categoryByIndex: [Int32: String]) -> [BtFile] {
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let extensionFilter = (fileExtension.hasPrefix(".") ? fileExtension.dropFirst() : fileExtension[...]).lowercased()
        return files.filter { file in
            (minimumSize == 0 || file.size >= minimumSize)
                && (categoryIDs.isEmpty || categoryByIndex[file.index].map(categoryIDs.contains) == true)
                && (needle.isEmpty || file.path.lowercased().contains(needle))
                && (extensionFilter.isEmpty || btFileExtension(file.path) == extensionFilter)
        }
    }
}

nonisolated enum BtSelectionSortColumn: String { case name, size }
nonisolated enum BtSelectionSortDirection: String {
    case original, ascending, descending

    var labelKey: String {
        switch self {
        case .original: "btFileSortOriginal"
        case .ascending: "btFileSortAscending"
        case .descending: "btFileSortDescending"
        }
    }
}

nonisolated struct BtSelectionSort {
    var column: BtSelectionSortColumn = .name
    var direction: BtSelectionSortDirection = .original

    mutating func toggle(_ nextColumn: BtSelectionSortColumn) {
        if column != nextColumn {
            column = nextColumn
            direction = .ascending
        } else {
            switch direction {
            case .original: direction = .ascending
            case .ascending: direction = .descending
            case .descending: direction = .original
            }
        }
    }

    func children(_ nodes: [BtNode]) -> [BtNode] {
        guard direction != .original else { return nodes }
        var ordered = nodes.enumerated().map { entry in
            let folder: Bool = if case .folder = entry.element { true } else { false }
            return (
                node: entry.element, order: entry.offset, folder: folder,
                name: column == .name ? entry.element.name.lowercased() : ""
            )
        }
        ordered.sort { lhs, rhs in
            if lhs.folder != rhs.folder { return lhs.folder }
            let comparison: Int
            switch column {
            case .name:
                comparison = lhs.name == rhs.name ? 0 : lhs.name < rhs.name ? -1 : 1
            case .size:
                let a = lhs.node.size, b = rhs.node.size
                comparison = a == b ? 0 : a < b ? -1 : 1
            }
            if comparison == 0 { return lhs.order < rhs.order }
            return direction == .ascending ? comparison < 0 : comparison > 0
        }
        return ordered.map(\.node)
    }
}

/// 全清单统计，不依赖筛选、排序或折叠。
nonisolated func btSelectionSummary(files: [BtFile], selected: Set<Int32>) -> (count: Int, size: Int64) {
    files.reduce(into: (count: 0, size: Int64(0))) { result, file in
        if selected.contains(file.index) {
            result.count += 1
            result.size = btAddingSize(result.size, file.size)
        }
    }
}
#endif
