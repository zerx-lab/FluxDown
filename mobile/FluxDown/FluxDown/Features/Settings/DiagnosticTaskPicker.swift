import FluxDomain
import FluxUI
import SwiftUI

struct TaskDiagnosticsButton: View {
    let task: DownloadTask
    @Environment(AppContainer.self) private var container

    var body: some View {
        if DiagnosticTask.allowed(task) {
            let target = DiagnosticTask(task, hostID: container.host.id)
            Button(L("downloadDiagTitle"), systemImage: "stethoscope") {
                guard target.hostID == container.host.id else { return }
                container.router.sheet = .diagnostics(target)
            }
        }
    }
}

/// 不切换下载栈或设置栈，关闭后保留详情页签、列表滚动及筛选。
struct TaskDiagnosticsSheet: View {
    let task: DiagnosticTask
    @Environment(\.dismiss) private var dismiss
    @State private var editor: ConfigEditor
    @State private var focus = SettingsFocus()

    init(task: DiagnosticTask, container: AppContainer) {
        self.task = task
        _editor = State(initialValue: ConfigEditor(transport: ContainerConfigTransport(container)))
    }

    var body: some View {
        NavigationStack {
            DiagnosticsPage(task: task)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) { Button(L("close")) { dismiss() } }
                }
        }
        .environment(editor)
        .environment(focus)
    }
}

struct DiagnosticTaskLabel: View {
    let task: DownloadTask
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(verbatim: DiagnosticTask.title(task))
                .lineLimit(expanded ? nil : 1).truncationMode(.middle)
                .onLongPressGesture { expanded.toggle() }
            HStack {
                Text(status)
                if task.createdAt > 0 {
                    Text(Date(timeIntervalSince1970: Double(task.createdAt)).formatted(date: .abbreviated, time: .standard))
                }
            }
            .font(.caption).foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var status: String {
        switch task.status {
        case .pending: L("statusPending")
        case .downloading: L("statusDownloading")
        case .paused: L("statusPaused")
        case .completed: L("statusCompleted")
        case .failed: L("statusError")
        case .preparing: L("statusPreparing")
        case .unknown: L("downloadDiagUnknown")
        }
    }
}

struct DiagnosticTaskPicker: View {
    let hostID: String
    @Binding var selected: DiagnosticTask?
    @Environment(AppContainer.self) private var container
    @Environment(\.dismiss) private var dismiss
    @State private var query = ""
    @State private var limit = 50

    var body: some View {
        let state = container.store.state
        NavigationStack {
            List {
                Button(L("downloadDiagEnvironment")) { selected = nil; dismiss() }
                if state.tasksLoading {
                    ProgressView()
                } else if !state.isReadOnly, hostID == container.host.id {
                    // HostStore 已按主机游标加载；查询时至多物化一页 + 一个向后哨兵。
                    let page = Array(state.tasks.reversed().lazy.filter { task in
                        DiagnosticTask.allowed(task) && (query.isEmpty || DiagnosticTask.title(task).localizedStandardContains(query))
                    }.prefix(limit + 1))
                    ForEach(page.prefix(limit)) { task in
                        Button {
                            let target = DiagnosticTask(task, hostID: hostID)
                            guard target.resolve(in: container.store.state, hostID: container.host.id) != nil else { return }
                            selected = target
                            dismiss()
                        } label: { DiagnosticTaskLabel(task: task) }
                    }
                    if page.count > limit {
                        Button(L("mobileDownloadDiagMore")) { limit += 50 }
                    } else if page.isEmpty, !query.isEmpty {
                        ContentUnavailableView.search(text: query)
                    }
                }
            }
            .navigationTitle(L("searchGroupTasks"))
            .navigationBarTitleDisplayMode(.inline)
            .searchable(text: $query, prompt: L("searchTasksPlaceholder"))
            .onChange(of: query) { limit = 50 }
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button(L("cancel")) { dismiss() } } }
        }
    }
}
