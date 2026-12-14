import FluxDomain
import FluxUI
import SwiftUI

/// X1 BT 文件 / X2 HLS 画质 / X3 插件变体：引擎发起的选择请求（`02-downloads.md` §16）。
///
/// - 请求从 `state.selections` 消失即关闭（含其它设备已答复）。
/// - 倒计时按 `deadlineUnixMs` 与当前时间重算（`CountdownRing`），到 0 以 `defaultChoice` 答复；
///   无截止（`hasDeadline == false`）时不显示倒计时、不自动答复。
/// - X1 取消 = 删除任务连同文件（同 GPUI，引擎撤回请求后 Sheet 关闭）；X3 取消答复 `.cancelled`，任务保持暂停；
///   X2 不可取消、不可划走。
/// - 下拉关闭 ≠ 取消：请求仍待处理，由根视图记入 `dismissedSelections`，下载页横幅可重新打开。
struct SelectionRequestSheet: View {
    let requestId: String

    @Environment(AppContainer.self) private var container

    var body: some View {
        SelectionHost(requestId: requestId, container: container)
    }
}

private struct SelectionHost: View {
    let requestId: String
    let container: AppContainer

    @Environment(\.dismiss) private var dismiss
    @State private var resolver: SelectionResolver
    /// 请求消失后的退场动画期间沿用最后一次内容。
    @State private var last: SelectionRequest?

    init(requestId: String, container: AppContainer) {
        self.requestId = requestId
        self.container = container
        _resolver = State(initialValue: SelectionResolver(container: container))
    }

    private var current: SelectionRequest? {
        container.store.state.selections.first { $0.requestId == requestId }
    }

    var body: some View {
        Group {
            if let shown = current ?? last {
                content(shown)
            } else {
                Color.clear
            }
        }
        .onChange(of: current, initial: true) { _, request in
            if let request {
                last = request
            } else {
                // 请求消失而不是我们答复的 → 其它设备已完成选择（或引擎已按默认处理）。
                if !resolver.wasOurs(requestId) {
                    container.toasts.show(text: L("mobileSelectionResolvedElsewhere"), tone: .info, systemImage: "checkmark.circle")
                }
                dismiss()
            }
        }
    }

    @ViewBuilder
    private func content(_ request: SelectionRequest) -> some View {
        let task = container.store.state.task(request.taskId)
        switch request.kind {
        #if FULL_FLAVOR
        case let .bt(files, saveDir):
            BtSelectionView(request: request, files: files, saveDir: saveDir, task: task, categories: container.store.state.categories, resolver: resolver, close: { dismiss() })
                .id(request.requestId)
        case let .variant(options):
            VariantSelectionView(request: request, options: options, task: task, resolver: resolver, close: { dismiss() })
                .id(request.requestId)
        case let .plugin(site, url, candidates):
            PluginChoiceView(
                request: request,
                site: site,
                url: url,
                candidates: candidates,
                task: task,
                resolver: resolver,
                close: { dismiss() }
            )
            .id(request.requestId)
        #else
        case .bt, .variant, .plugin:
            // store 构建不处理（`SelectionRequest.isPresentable`），根视图不会以此路由呈现。
            EmptyView()
        #endif
        case let .hls(options):
            HlsSelectionView(request: request, options: options, task: task, resolver: resolver, close: { dismiss() })
                .id(request.requestId)
        case .fileExists:
            // 聚合进 `.fileConflicts` 路由（`FileConflictSheet`），不会以单请求 Sheet 呈现。
            EmptyView()
        }
    }
}

private func hlsLabel(height: Int64, bandwidth: Int64) -> String {
    height > 0 ? "\(height)p" : L("mobileKbps", ["n": bandwidth / 1000])
}

#if FULL_FLAVOR
// MARK: - X1 · BT 文件

private let btMinimumSizes: [Int64] = [0, 10 << 20, 100 << 20, 1 << 30]

/// Preset thresholds stay binary (10 << 20 …); only the suffix follows the display preference.
private func btMinimumSizeLabel(_ size: Int64, units: FileSizeUnits) -> String {
    let iec = units == .iec
    switch size {
    case 0: return L("btFilterAnySize")
    case 1 << 30: return iec ? "1 GiB" : "1 GB"
    default: return "\(size >> 20) \(iec ? "MiB" : "MB")"
    }
}

func btSelectionDestination(initial: String, input: String, isLocalHost: Bool) -> (isValid: Bool, saveDirOverride: String?) {
    // The embedded engine already has the destination chosen at task creation.
    guard !isLocalHost else { return (true, nil) }
    let path = input.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !path.isEmpty, path != initial.trimmingCharacters(in: .whitespacesAndNewlines) else { return (true, nil) }
    return isValidSaveDir(path) ? (true, path) : (false, nil)
}

private struct BtSelectionView: View {
    let request: SelectionRequest
    let files: [BtFile]
    let task: DownloadTask?
    let resolver: SelectionResolver
    let close: SelectionClose
    private let categoryRules: [TaskCategory]
    private let categoryByIndex: [Int32: String]
    private let categoryCounts: [String: Int]
    private let extensions: [String]

    @Environment(AppContainer.self) private var container
    @State private var timing: SelectionTiming
    @State private var tree: BtFolderNode
    @State private var selected: Set<Int32>
    @State private var collapsed: Set<String>
    @State private var filtersExpanded = false
    @State private var filter = BtSelectionFilter()
    @State private var sort = BtSelectionSort()
    /// 「名称」预填值（任务当前显示名）与输入；确认时经 `btNameOutcome` 只在改过时提交 `customName`。
    @State private var initialName: String
    @State private var name: String

    private let initialSaveDir: String
    @State private var saveDir: String

    init(request: SelectionRequest, files: [BtFile], saveDir: String, task: DownloadTask?, categories: [TaskCategory], resolver: SelectionResolver, close: @escaping SelectionClose) {
        self.request = request
        self.files = files
        self.task = task
        self.resolver = resolver
        self.close = close
        let index = CategoryIndex(categories.isEmpty ? TaskCategory.builtin : categories)
        let rules = index.ordered
        let other = rules.first(where: \.isOther)
        let fallback = TaskCategory.builtin.filter(\.isOther)
        var seen = Set<String>()
        categoryRules = (other == nil ? rules + fallback : rules).filter { seen.insert($0.id).inserted }
        let otherID = other?.id ?? fallback.first?.id ?? "builtin_other"
        let classified: [(Int32, String)] = files.count > 1 ? files.map { file in
            (file.index, index.categoryOfFileName(String(btFileName(file.path)))?.id ?? otherID)
        } : []
        categoryByIndex = Dictionary(classified, uniquingKeysWith: { first, _ in first })
        categoryCounts = classified.reduce(into: [:]) { $0[$1.1, default: 0] += 1 }
        extensions = Set(files.map { btFileExtension($0.path) }.filter { !$0.isEmpty }).sorted()
        let root = buildBtTree(files)
        var defaults: [Int32] = []
        if case let .bt(indices, _, _) = request.defaultChoice { defaults = indices }
        let start = initialBtSelection(files: files, defaultIndices: defaults)
        _timing = State(initialValue: SelectionTiming(request))
        _tree = State(initialValue: root)
        _selected = State(initialValue: start)
        _collapsed = State(initialValue: defaultCollapsedFolders(root, fileCount: files.count))
        let displayName = task?.fileName ?? ""
        _initialName = State(initialValue: displayName)
        _name = State(initialValue: displayName)
        initialSaveDir = saveDir
        _saveDir = State(initialValue: saveDir)
    }

    /// 只有清单里有目录时文件行才需要让出折叠箭头的位置（箭头 32 + 间距 8）；纯文件清单左对齐。
    private var chevronGutter: CGFloat {
        tree.children.contains { if case .folder = $0 { true } else { false } } ? 40 : 0
    }

    var body: some View {
        let filtering = filtersExpanded && filter.isActive
        let destination = btSelectionDestination(initial: initialSaveDir, input: saveDir, isLocalHost: container.isLocalHost)
        let visibleTree = filtering ? buildBtTree(filter.matchingFiles(files, categoryByIndex: categoryByIndex)) : tree
        let rows = flattenBtTree(visibleTree, collapsed: filtering ? [] : collapsed, sort: sort)
        let summary = btSelectionSummary(files: files, selected: selected)
        let sizeText = Format.bytes(summary.size).description
        NavigationStack {
            List {
                Section {
                    SelectionTaskRow(task: task)
                } header: {
                    Text(files.count == 1 ? L("btFileSelectDescSingle") : L("btFileSelectDesc", ["count": files.count]))
                        .textCase(nil)
                }
                Section {
                    TextField(L("btFileColumnName"), text: $name)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .submitLabel(.done)
                } header: {
                    Text(L("btFileColumnName"))
                        .textCase(nil)
                }
                Section {
                    if container.isLocalHost {
                        Text(saveDir.isEmpty ? LocalPaths.documents.path : saveDir)
                            .font(.footnote.monospaced())
                            .lineLimit(2)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                    } else {
                        TextField(L("saveDir"), text: $saveDir)
                            .font(.callout.monospaced())
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        if !destination.isValid {
                            Label(L("mobileSaveDirInvalid"), systemImage: FluxSymbol.failure)
                                .font(.footnote)
                                .foregroundStyle(Color.fdStatusFailedText)
                        }
                    }
                } header: {
                    Text(L("saveDir")).textCase(nil)
                }
                if files.count > 1 {
                    Section {
                        DisclosureGroup(isExpanded: $filtersExpanded) {
                            filterControls
                        } label: {
                            Text(L(filtersExpanded ? "btFilterHide" : "btFilterShow"))
                        }
                    }
                    Section {
                        HStack {
                            sortButton(.name, key: "btFileColumnName")
                            Spacer()
                            sortButton(.size, key: "btFileColumnSize")
                        }
                        .buttonStyle(.borderless)
                    }
                }
                Section {
                    if filtering && rows.isEmpty {
                        Text(L("btFilterNoMatches")).foregroundStyle(.secondary)
                    }
                    ForEach(rows, id: \.id) { node in
                        row(node, filtering: filtering)
                    }
                } header: {
                    toolbarRow(sizeText, indices: visibleTree.indices, filtering: filtering, count: summary.count)
                }
            }
            .listStyle(.insetGrouped)
            .navigationTitle(L("btFileSelectTitle"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    // BT 取消 = 删除任务（同 GPUI / Web / Android，不弹「放弃选择」：那句文案承诺任务保持暂停）
                    Button(L("cancel"), systemImage: FluxSymbol.close) { resolver.cancel(request, onSuccess: close) }
                }
            }
            .toolbar {
                SelectionBar(timing: timing, onExpire: { resolver.applyDefault(request, onSuccess: close) }) {
                    Button {
                        resolver.resolve(
                            request,
                            .bt(
                                indices: selected.sorted(),
                                saveDir: destination.saveDirOverride,
                                customName: btNameOutcome(initial: initialName, input: name)
                            ),
                            successToast: L("mobileDownloadStarted"),
                            userInitiated: true,
                            onSuccess: close
                        )
                    } label: {
                        Text(L("btFileSelectConfirm", ["count": summary.count, "size": sizeText]))
                            .monospacedDigit()
                            .lineLimit(1)
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(selected.isEmpty || !destination.isValid)
                }
            }
        }
        .presentationDetents([.large])
        .presentationDragIndicator(.visible)
    }

    private var filterControls: some View {
        VStack(alignment: .leading, spacing: 8) {
            TextField(L("webSelectionFilterPlaceholder"), text: $filter.query)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            ScrollView(.horizontal) {
                HStack {
                    ForEach(categoryRules, id: \.id) { category in
                        if let count = categoryCounts[category.id] {
                            let kind = category.id
                            let active = filter.categoryIDs.contains(kind)
                            Button {
                                if active { filter.categoryIDs.remove(kind) } else { filter.categoryIDs.insert(kind) }
                            } label: {
                                Text("\(category.displayName) \(count)")
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 6)
                                    .foregroundStyle(active ? Color.accentColor : Color.primary)
                                    .background(active ? Color.accentColor.opacity(0.18) : Color.secondary.opacity(0.12), in: Capsule())
                            }
                            .buttonStyle(.plain)
                            .accessibilityAddTraits(active ? [.isSelected] : [])
                        }
                    }
                }
            }
            Picker(L("btFilterMinSize"), selection: $filter.minimumSize) {
                ForEach(btMinimumSizes, id: \.self) { size in
                    Text(btMinimumSizeLabel(size, units: container.appearance.fileSizeUnits)).tag(size)
                }
            }
            .pickerStyle(.menu)
            Picker(L("btFileExtensionAll"), selection: $filter.fileExtension) {
                Text(L("btFileExtensionAll")).tag("")
                ForEach(extensions, id: \.self) { ext in
                    Text("." + ext).tag(ext)
                }
            }
            .pickerStyle(.menu)
        }
    }

    private func sortButton(_ column: BtSelectionSortColumn, key: String) -> some View {
        let direction = sort.column == column ? sort.direction : .original
        let symbol = switch direction {
        case .original: "arrow.up.arrow.down"
        case .ascending: "arrow.up"
        case .descending: "arrow.down"
        }
        return Button { sort.toggle(column) } label: {
            Label(L(key), systemImage: symbol)
        }
        .accessibilityValue(L(direction.labelKey))
    }

    private func toolbarRow(_ sizeText: String, indices: [Int32], filtering: Bool, count: Int) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Button(L(filtering ? "btFilterSelectVisible" : "btFileSelectAll")) {
                    selected.formUnion(indices)
                    FluxHaptic.selection.play()
                }
                Button(L(filtering ? "btFilterClearVisible" : "deselectAll")) {
                    if filtering { selected.subtract(indices) } else { selected.removeAll() }
                    FluxHaptic.selection.play()
                }
            }
            .disabled(indices.isEmpty)
            Text(L("selectedCount", ["n": count]) + " · " + sizeText)
                .font(.footnote.monospacedDigit())
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .buttonStyle(.borderless)
        .font(.subheadline)
        .textCase(nil)
    }

    @ViewBuilder
    private func row(_ node: BtNode, filtering: Bool) -> some View {
        let indent = CGFloat(min(max(node.depth, 0), 4)) * 18
        switch node {
        case let .folder(folder):
            let state = btFolderState(folder, selected: selected)
            let isCollapsed = !filtering && collapsed.contains(folder.path)
            HStack(spacing: 8) {
                Button(isCollapsed ? L("mobileExpand") : L("mobileCollapse"), systemImage: "chevron.down") {
                    if isCollapsed { collapsed.remove(folder.path) } else { collapsed.insert(folder.path) }
                }
                .labelStyle(.iconOnly)
                .font(.footnote.weight(.semibold))
                .foregroundStyle(.secondary)
                .rotationEffect(.degrees(isCollapsed ? -90 : 0))
                .fluxAnimation(.snappy, value: isCollapsed)
                .buttonStyle(.borderless)
                .frame(minWidth: 32, minHeight: 44)
                .disabled(filtering)
                Button {
                    if state == .on { selected.subtract(folder.indices) } else { selected.formUnion(folder.indices) }
                    FluxHaptic.selection.play()
                } label: {
                    HStack(spacing: 10) {
                        checkbox(state)
                        Image(systemName: FluxSymbol.folder).foregroundStyle(.secondary)
                        Text(folder.name).lineLimit(1).truncationMode(.middle)
                        Spacer(minLength: 8)
                        Text(Format.bytes(folder.size).description)
                            .font(.footnote.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(folder.name)
                .accessibilityValue(Format.bytes(folder.size).description)
                .accessibilityAddTraits(state == .on ? [.isSelected] : [])
            }
            .padding(.leading, indent)
        case let .file(name, _, file):
            let on = selected.contains(file.index)
            Button {
                if on { selected.remove(file.index) } else { selected.insert(file.index) }
                FluxHaptic.selection.play()
            } label: {
                HStack(spacing: 10) {
                    checkbox(on ? .on : .off)
                    Image(systemName: FileKind.from(fileName: name).symbolName).foregroundStyle(.secondary)
                    Text(name).lineLimit(1).truncationMode(.middle)
                    Spacer(minLength: 8)
                    Text(Format.bytes(file.size).description)
                        .font(.footnote.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .padding(.leading, indent + chevronGutter)
            .accessibilityLabel(name)
            .accessibilityValue(Format.bytes(file.size).description)
            .accessibilityAddTraits(on ? [.isSelected] : [])
        }
    }

    private func checkbox(_ state: BtCheckState) -> some View {
        Image(systemName: {
            switch state {
            case .off: "circle"
            case .on: "checkmark.circle.fill"
            case .mixed: "minus.circle.fill"
            }
        }())
        .font(.title3)
        .foregroundStyle(state == .off ? Color.secondary : Color.accentColor)
        .accessibilityHidden(true)
    }
}
#endif

// MARK: - X2 · HLS 画质

private struct HlsSelectionView: View {
    let request: SelectionRequest
    let task: DownloadTask?
    let resolver: SelectionResolver
    let close: SelectionClose

    @State private var timing: SelectionTiming
    @State private var sorted: [HlsOption]
    @State private var selected: Int32?

    init(request: SelectionRequest, options: [HlsOption], task: DownloadTask?, resolver: SelectionResolver, close: @escaping SelectionClose) {
        self.request = request
        self.task = task
        self.resolver = resolver
        self.close = close
        let list = options.sorted { $0.bandwidth > $1.bandwidth }
        var defaultIndex: Int32?
        if case let .hls(index) = request.defaultChoice { defaultIndex = index }
        _timing = State(initialValue: SelectionTiming(request))
        _sorted = State(initialValue: list)
        _selected = State(initialValue: list.first { $0.index == defaultIndex }?.index ?? list.first?.index)
    }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    SelectionTaskRow(task: task)
                } header: {
                    Text(L("hlsQualityDesc")).textCase(nil)
                }
                Section {
                    ForEach(Array(sorted.enumerated()), id: \.element.index) { offset, option in
                        Button {
                            selected = option.index
                            FluxHaptic.selection.play()
                        } label: {
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(hlsLabel(height: option.height, bandwidth: option.bandwidth))
                                    if let subtitle = subtitle(option) {
                                        Text(subtitle).font(.footnote).foregroundStyle(.secondary)
                                    }
                                }
                                Spacer(minLength: 8)
                                if offset == 0 {
                                    Text(L("mobileQualityBest")).font(.footnote).foregroundStyle(.secondary)
                                }
                                if option.index == selected {
                                    Image(systemName: FluxSymbol.done).foregroundStyle(.tint).fontWeight(.semibold)
                                }
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityAddTraits(option.index == selected ? [.isSelected] : [])
                    }
                }
            }
            .listStyle(.insetGrouped)
            .navigationTitle(L("hlsQualityTitle"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                SelectionBar(timing: timing, onExpire: { resolver.applyDefault(request, onSuccess: close) }) {
                    Button {
                        guard let pick = sorted.first(where: { $0.index == selected }) else { return }
                        resolver.resolve(
                            request,
                            .hls(index: pick.index),
                            successToast: L("mobileSelectionPicked", ["label": hlsLabel(height: pick.height, bandwidth: pick.bandwidth)]),
                            userInitiated: true,
                            onSuccess: close
                        )
                    } label: {
                        Text(L("confirm"))
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(selected == nil)
                }
            }
        }
        .interactiveDismissDisabled()
        .presentationDetents([.medium, .large])
    }

    private func subtitle(_ o: HlsOption) -> String? {
        var parts: [String] = []
        if o.width > 0, o.height > 0 { parts.append("\(o.width)×\(o.height)") }
        if o.bandwidth > 0 { parts.append(L("mobileKbps", ["n": o.bandwidth / 1000])) }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }
}

#if FULL_FLAVOR
// MARK: - X3 · 插件变体

private struct VariantSelectionView: View {
    let request: SelectionRequest
    let options: [VariantOption]
    let task: DownloadTask?
    let resolver: SelectionResolver
    let close: SelectionClose

    @State private var timing: SelectionTiming
    @State private var selected: Int32?

    init(request: SelectionRequest, options: [VariantOption], task: DownloadTask?, resolver: SelectionResolver, close: @escaping SelectionClose) {
        self.request = request
        self.options = options
        self.task = task
        self.resolver = resolver
        self.close = close
        var defaultIndex: Int32?
        if case let .variant(index) = request.defaultChoice { defaultIndex = index }
        _timing = State(initialValue: SelectionTiming(request))
        _selected = State(initialValue: options.first { $0.index == defaultIndex }?.index ?? options.first?.index)
    }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    SelectionTaskRow(task: task)
                } header: {
                    Text(L("resolveVariantDesc")).textCase(nil)
                }
                Section {
                    ForEach(options, id: \.index) { option in
                        Button {
                            selected = option.index
                            FluxHaptic.selection.play()
                        } label: {
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(option.label)
                                    if let subtitle = subtitle(option) {
                                        Text(subtitle).font(.footnote).foregroundStyle(.secondary)
                                    }
                                }
                                Spacer(minLength: 8)
                                if option.totalBytes > 0 {
                                    Text(Format.bytes(option.totalBytes).description)
                                        .font(.footnote.monospaced())
                                        .foregroundStyle(.secondary)
                                }
                                if option.index == selected {
                                    Image(systemName: FluxSymbol.done).foregroundStyle(.tint).fontWeight(.semibold)
                                }
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityAddTraits(option.index == selected ? [.isSelected] : [])
                    }
                }
            }
            .listStyle(.insetGrouped)
            .navigationTitle(L("resolveVariantTitle"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L("cancel"), systemImage: FluxSymbol.close) { resolver.cancel(request, onSuccess: close) }
                }
            }
            .toolbar {
                SelectionBar(timing: timing, onExpire: { resolver.applyDefault(request, onSuccess: close) }) {
                    Button {
                        guard let pick = options.first(where: { $0.index == selected }) else { return }
                        resolver.resolve(
                            request,
                            .variant(index: pick.index),
                            successToast: L("mobileSelectionPicked", ["label": pick.label]),
                            userInitiated: true,
                            onSuccess: close
                        )
                    } label: {
                        Text(L("confirm"))
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(selected == nil)
                }
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func subtitle(_ o: VariantOption) -> String? {
        var parts: [String] = []
        if !o.container.isEmpty { parts.append(o.container) }
        if o.width > 0, o.height > 0 { parts.append("\(o.width)×\(o.height)") }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }
}

// MARK: - 插件选择（同站点多个插件命中）

private struct PluginChoiceView: View {
    let request: SelectionRequest
    let site: String
    let url: String
    let candidates: [PluginCandidate]
    let task: DownloadTask?
    let resolver: SelectionResolver
    let close: SelectionClose

    @State private var timing: SelectionTiming
    @State private var selected: String?
    @State private var remember = false
    private let defaultIdentity: String?

    init(
        request: SelectionRequest,
        site: String,
        url: String,
        candidates: [PluginCandidate],
        task: DownloadTask?,
        resolver: SelectionResolver,
        close: @escaping SelectionClose
    ) {
        self.request = request
        self.site = site
        self.url = url
        self.candidates = candidates
        self.task = task
        self.resolver = resolver
        self.close = close
        var fallback: String?
        if case let .plugin(identity, _) = request.defaultChoice { fallback = identity }
        defaultIdentity = fallback
        _timing = State(initialValue: SelectionTiming(request))
        _selected = State(initialValue: candidates.first { $0.identity == fallback }?.identity ?? candidates.first?.identity)
    }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    SelectionTaskRow(task: task)
                    Text(url)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                } header: {
                    Text(L("pluginChoiceDesc", ["count": candidates.count, "site": site])).textCase(nil)
                }
                Section {
                    ForEach(candidates, id: \.identity) { candidate in
                        Button {
                            selected = candidate.identity
                            FluxHaptic.selection.play()
                        } label: {
                            row(candidate)
                        }
                        .buttonStyle(.plain)
                        .accessibilityAddTraits(candidate.identity == selected ? [.isSelected] : [])
                    }
                }
                Section {
                    Toggle(L("pluginChoiceRemember", ["site": site]), isOn: $remember)
                } footer: {
                    Text(L("pluginChoiceRememberHint"))
                }
            }
            .listStyle(.insetGrouped)
            .navigationTitle(L("pluginChoiceTitle"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L("cancel"), systemImage: FluxSymbol.close) { resolver.cancel(request, onSuccess: close) }
                }
            }
            .toolbar {
                SelectionBar(timing: timing, onExpire: { resolver.applyDefault(request, onSuccess: close) }) {
                    Button {
                        guard let pick = candidates.first(where: { $0.identity == selected }) else { return }
                        resolver.resolve(
                            request,
                            .plugin(identity: pick.identity, remember: remember),
                            successToast: L("mobileSelectionPicked", ["label": pick.name]),
                            userInitiated: true,
                            onSuccess: close
                        )
                    } label: {
                        Text(L("pluginChoiceConfirm"))
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(selected == nil)
                }
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func row(_ candidate: PluginCandidate) -> some View {
        let isSelected = candidate.identity == selected
        return HStack(alignment: .top, spacing: 10) {
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(candidate.name).fontWeight(.medium)
                    if candidate.identity == defaultIdentity {
                        Text(L("pluginChoiceDefaultBadge"))
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.tint)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(.tint.opacity(0.15), in: Capsule())
                    }
                }
                Text("v\(candidate.version) · \(candidate.identity)")
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                if !candidate.description.isEmpty {
                    Text(candidate.description)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
            }
            Spacer(minLength: 8)
            Image(systemName: isSelected ? "checkmark.circle.fill" : "circle")
                .foregroundStyle(isSelected ? AnyShapeStyle(.tint) : AnyShapeStyle(.tertiary))
                .imageScale(.large)
        }
        .contentShape(Rectangle())
    }
}
#endif
