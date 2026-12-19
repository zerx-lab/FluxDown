import FluxDomain
import FluxUI
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// 设置与任务共用同一页。自动入口只读主机快照，写入、线路和旧环境工具分开确认。
struct DiagnosticsPage: View {
    @Environment(AppContainer.self) private var container
    @Environment(HostStore.self) private var store
    @Environment(SettingsFocus.self) private var focus
    @Environment(\.openURL) private var openURL
    @State private var selected: DiagnosticTask?
    @State private var model = DownloadDiagnostics()
    @State private var tools = DiagnosticsModel()
    @State private var showTools = false
    @State private var showLogs = false
    @State private var picker = false
    @State private var queues = false
    @State private var request: SelectionRequest?
    @State private var prompt: Confirmation?
    @State private var reconnectFailed = false
    @State private var exporting = false
    @State private var visible = false

    private struct Confirmation {
        let scope: DiagnosticScope
        let action: Prompt
    }

    private enum Prompt {
        case tools, repair(DiagnosticCheckDto, String), retry(String)
    }

    init(task: DiagnosticTask? = nil) { _selected = State(initialValue: task) }

    private var scope: DiagnosticScope { DiagnosticScope(container: container, selected: selected) }

    var body: some View {
        let context = scope
        SettingsPage(title: L("downloadDiagTitle")) {
            controls(context)
            if context == model.scope, let report = model.report {
                results(report, context)
            }
            environment(context)
        }
        .onAppear {
            visible = true
            revealTools()
            if let selected, selected.hostID != context.hostID {
                self.selected = nil
            } else {
                model.refresh(context, container: container)
            }
        }
        .onChange(of: focus.revision) { revealTools() }
        .onChange(of: model.accessDenied) { _, denied in
            if denied {
                tools.clear()
                picker = false
                queues = false
                request = nil
                prompt = nil
                showLogs = false
                exporting = false
            }
        }
        .onChange(of: context) { old, next in
            guard visible else { return }
            exporting = false
            tools.clear()
            prompt = nil
            if old.hostID != next.hostID || old.generation != next.generation || old.snapshot != next.snapshot || !next.live {
                reconnectFailed = false
                picker = false
                queues = false
                request = nil
                showLogs = false
            }
            if let selected, selected.hostID != next.hostID {
                self.selected = nil
                model.invalidate()
            } else {
                model.refresh(next, container: container)
            }
        }
        .onDisappear {
            visible = false
            exporting = false
            model.invalidate()
            tools.clear()
            prompt = nil
        }
        .sheet(isPresented: $picker) { DiagnosticTaskPicker(hostID: context.hostID, selected: $selected) }
        .sheet(isPresented: $queues) {
            QueueManagerSheet(focusedQueueID: context.stage.map { normalizedQueueId($0.queue) })
        }
        .sheet(item: $request) { selection in
            if selection.fileConflict != nil { FileConflictSheet(focused: selection) }
            else { SelectionRequestSheet(requestId: selection.requestId) }
        }
        .sheet(item: Binding(get: { model.pending }, set: { value in
            if value == nil, model.pending != nil { model.cancel() }
        })) { plan in
            if let raw = plan.checks.first, let check = DiagnosticCheck(rawValue: raw) {
                NavigationStack {
                    Form {
                        Section {
                            Text(verbatim: container.host.localizedName)
                            Text(verbatim: plan.target).fixedSize(horizontal: false, vertical: true)
                            Text(check.effect)
                        }
                        Button(L("confirm")) { model.run(plan, container: container) }
                            .disabled(model.pending?.ticket != plan.ticket)
                    }
                    .navigationTitle(check.title)
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) { Button(L("cancel")) { model.cancel() } }
                    }
                }
            }
        }
        .alert(L("downloadDiagTitle"), isPresented: Binding(
            get: { prompt != nil }, set: { if !$0 { prompt = nil } }
        ), presenting: prompt) { confirmation in
            Button(L("cancel"), role: .cancel) {}
            Button(L("confirm")) { perform(confirmation.action, confirmation.scope) }
        } message: { item in
            Text(verbatim: confirmation(item.action))
        }
    }

    private func revealTools() {
        guard let target = focus.target else { return }
        if target.hasPrefix("logs.") { showLogs = true; showTools = true }
        if target == "diagnostics.run" || target.hasPrefix("diagnostics.device.") { showTools = true }
    }

    @ViewBuilder
    private func controls(_ context: DiagnosticScope) -> some View {
        Section {
            Menu {
                HostTitleMenuItems(status: store.state.connection.statusText)
            } label: {
                Label(container.host.localizedName, systemImage: container.host.symbolName)
                    .lineLimit(1).truncationMode(.middle)
            }
            .disabled(container.isSwitching)
            Button { picker = true } label: {
                if let task = selected?.resolve(in: store.state, hostID: context.hostID) {
                    DiagnosticTaskLabel(task: task)
                } else {
                    Label(L(selected == nil ? "downloadDiagEnvironment" : "searchTasksPlaceholder"), systemImage: "list.bullet")
                }
            }
            .disabled(!context.live || context.loading || model.accessDenied)
            if !context.live {
                if container.isSwitching || store.state.connection == .connecting {
                    ProgressView(L("mobileHostConnConnecting"))
                } else {
                    Text(L("mobileDownloadDiagOffline"))
                    reconnectButton(context)
                }
            } else if context.loading {
                ProgressView()
            } else if selected != nil, context.stage == nil {
                Text(L("mobileDownloadDiagSelectAgain"))
                Button(L("downloadDiagEnvironment")) { selected = nil }
            } else if !context.supported {
                Text(L("mobileDownloadDiagLegacy"))
            } else {
                Button(L("downloadDiagQuick"), systemImage: "arrow.clockwise") {
                    model.refresh(context, container: container)
                }
                .disabled(model.busy || tools.isBusy)
                .settingsRow("diagnostics.quick")
                if model.running {
                    ProgressView(L("doctorRunning"))
                    if model.canCancel { Button(L("cancel"), role: .cancel) { model.cancel() } }
                }
            }
            if let message = model.message { Text(message).foregroundStyle(.secondary) }
            if reconnectFailed { Text(L("mobileDiagEngineFailedHint")) }
            if context.live, model.report?.findings.contains(where: { $0.code == "hostOffline" }) == true {
                reconnectButton(context)
            }
        }
    }

    @ViewBuilder
    private func reconnectButton(_ context: DiagnosticScope) -> some View {
        Button(L("mobileDownloadDiagReconnect")) {
            let host = container.host
            Task {
                guard context.matches(container) else { return }
                reconnectFailed = false
                let result = await container.switchHost(host, remember: false, forceReconnect: true)
                if case .failure = result, container.host.id == context.hostID { reconnectFailed = true }
            }
        }
    }


    @ViewBuilder
    private func results(_ report: DownloadDiagnosticReport, _ context: DiagnosticScope) -> some View {
        let normal = report.findings.filter { $0.severity == .ok }
        let incomplete = report.findings.filter { if case .unknown = $0.severity { true } else { false } }
        Section {
            ForEach(report.findings.indices, id: \.self) { index in
                let finding = report.findings[index]
                switch finding.severity {
                case .error, .warn, .info: findingRow(finding, context)
                case .ok, .unknown: EmptyView()
                }
            }
            if !normal.isEmpty {
                DisclosureGroup(L("diagPcOk", ["count": normal.count])) {
                    ForEach(normal.indices, id: \.self) { index in findingRow(normal[index], context) }
                }
            }
            if !incomplete.isEmpty || report.findings.isEmpty {
                Text(L("webDiagIncomplete")).foregroundStyle(.secondary)
                if report.findings.isEmpty || incomplete.contains(where: { !$0.known }) {
                    Text(L("downloadDiagUnknown"))
                }
                ForEach(incomplete.indices, id: \.self) { index in
                    if incomplete[index].known { findingRow(incomplete[index], context) }
                }
            }
        } footer: {
            if let collected = model.collectedAt {
                Text(L("webDiagReceived", ["time": collected.formatted(date: .abbreviated, time: .standard)]))
            }
        }
        let checks = DiagnosticCheck.allCases.filter { report.offers($0) }
        Section(L("downloadDiagDeep")) {
            if checks.isEmpty {
                Text(L("webDiagNoChecks")).foregroundStyle(.secondary)
            } else {
                ForEach(checks) { check in
                    Button(check.title) { model.plan(check, container: container) }
                        .disabled(model.busy || tools.isBusy)
                }
            }
        }
        let summary = report.summary
        if !summary.isEmpty {
            Section {
                DisclosureGroup(L("webDiagDetails")) {
                    ForEach(report.findings.indices, id: \.self) { index in
                        let finding = report.findings[index]
                        if finding.known {
                            LabeledContent(finding.layerTitle) {
                                Text(verbatim: finding.code).font(.fluxMono).lineLimit(1).truncationMode(.middle)
                            }
                        }
                    }
                }
                DisclosureGroup(L("mobileDownloadDiagPreview")) {
                    Text(L("diagPcPrivacy")).font(.footnote).foregroundStyle(.secondary)
                    Text(verbatim: summary).font(.fluxMono).textSelection(.enabled)
                    Button(L("doctorCopyReport"), systemImage: FluxSymbol.copy) {
                        guard context.matches(container), model.report?.reportId == report.reportId else { return }
                        UIPasteboard.general.string = summary
                        container.toasts.show(text: L("doctorCopied"), tone: .success)
                    }
                    Button(L("webDiagExport"), systemImage: "doc.text") {
                        guard context.matches(container), model.report?.reportId == report.reportId else { return }
                        exporting = true
                    }
                    .fileExporter(isPresented: $exporting, document: exporting ? DiagnosticSummaryDocument(summary) : nil,
                                  contentType: .plainText, defaultFilename: "fluxdown-diagnostics.txt") { result in
                        if case .failure = result { container.toasts.show(text: L("webDiagShareFailed"), tone: .error) }
                    }
                    ShareLink(item: summary) { Label(L("mobileDiagShareReport"), systemImage: FluxSymbol.share) }
                }
                .id(report.reportId)
                .settingsRow("diagnostics.copy")
            }
        }
    }

    @ViewBuilder
    private func findingRow(_ finding: DownloadFinding, _ context: DiagnosticScope) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            DiagnosticsLevelBadge(level: finding.severity)
            Text(finding.title).fixedSize(horizontal: false, vertical: true)
            if finding.known, !model.busy, !tools.isBusy {
                switch finding.action {
                case "queue" where store.state.has(HostCapability.daemonQueues):
                    Button(L("mobileDownloadDiagQueue")) { queues = true }
                case "settings":
                    if finding.layer == "network" {
                        NavigationLink(L("settingsCatProxy")) { NetworkPage() }
                    } else {
                        NavigationLink(L("settingsCatDownload")) { DownloadPage() }
                    }
                case "selection":
                    if let choice = context.stage?.selection, choice.isPresentable {
                        Button(L("mobileDownloadDiagSelection")) {
                            guard context.matches(container) else { return }
                            request = choice
                        }
                    }
                case "retry" where context.stage?.status == .paused || context.stage?.status == .failed:
                    Button(L("mobileRetry")) { prompt = Confirmation(scope: context, action: .retry(finding.code)) }
                case "environment":
                    Button(L("mobileDownloadDiagOther")) { showTools = true; focus.request("diagnostics.run") }
                default: EmptyView()
                }
            }
        }
        .buttonStyle(.borderless)
    }

    @ViewBuilder
    private func environment(_ context: DiagnosticScope) -> some View {
        Section {
            DisclosureGroup(L("mobileDownloadDiagOther"), isExpanded: $showTools) {
                SettingsActionRow(title: L("doctorRun"), runningTitle: L("doctorRunning"), systemImage: "stethoscope",
                                  isRunning: tools.isRunning) { prompt = Confirmation(scope: context, action: .tools) }
                    .disabled(tools.isBusy || model.busy || container.isSwitching || model.accessDenied)
                    .settingsRow("diagnostics.run")
                if let message = tools.message { Text(message) }
                if tools.issueCount > 0 {
                    Text(L("doctorIssuesFound", ["n": tools.issueCount])).foregroundStyle(.secondary)
                }
                if let last = tools.lastRunAt {
                    Text(L("doctorLastRun", ["time": last.formatted(date: .abbreviated, time: .standard)]))
                        .font(.footnote).foregroundStyle(.secondary)
                }
                if !tools.device.isEmpty {
                    Text(L("mobileDiagSectionDevice")).font(.headline)
                    ForEach(tools.device) { check in
                        DiagnosticsCheckRow(
                            title: check.title, subtitle: nil, detail: check.detail, level: check.level, hint: check.hint,
                            repairTitle: check.canOpenSettings ? L("doctorActionOpenSettings") : nil,
                            repairBusy: false, repairDisabled: false
                        ) {
                            guard let url = URL(string: UIApplication.openSettingsURLString) else { return }
                            openURL(url) { accepted in
                                if !accepted { container.toasts.show(text: L("mobileNoSettingsApp"), tone: .error) }
                            }
                        }
                        .settingsRow(Self.deviceRowID(check.id))
                    }
                }
                if !tools.checks.isEmpty {
                    Text(L("mobileDiagSectionHost", ["name": container.host.localizedName])).font(.headline)
                    ForEach(tools.checks.indices, id: \.self) { index in
                        let check = tools.checks[index]
                        let repair = DiagnosticsLogic.repair(for: check, hasLabel: { L10n.shared.has($0) })
                        let tag = String(index)
                        DiagnosticsCheckRow(
                            title: DiagnosticsModel.label(check), subtitle: check.target.isEmpty ? nil : check.target,
                            detail: check.detail, level: check.level, hint: DiagnosticsModel.hintText(check) ?? "",
                            repairTitle: repair.map { L(DiagnosticsLogic.actionKey($0.action)) },
                            repairBusy: tools.repairingTag == tag, repairDisabled: tools.isBusy || model.busy || !context.live
                        ) { prompt = Confirmation(scope: context, action: .repair(check, tag)) }
                    }
                }
                if let version = tools.hostVersion, let platform = tools.platform {
                    DisclosureGroup(L("doctorEnvTitle")) {
                        SettingsInfoRow(title: L("currentVersion"), value: version)
                        SettingsInfoRow(title: L("mobileDiagEnvPlatform"), value: platform)
                        if let env = tools.environment {
                            SettingsInfoRow(title: L("doctorCheckDaemon"), value: env.service.serviceVersion + " · " +
                                L("mobileDiagEnvCounts", ["tasks": env.tasks, "queues": env.queues, "groups": env.groups]))
                        }
                    }
                }
                if !model.accessDenied { Toggle(L("mobileLogsTitle"), isOn: $showLogs) }
            }
        }
        if showTools && showLogs && !model.accessDenied { LogsSection() }
    }

    private func confirmation(_ action: Prompt) -> String {
        let name = container.host.localizedName
        switch action {
        case .tools:
            #if FULL_FLAVOR
            return [name, L("mobileDownloadDiagManual"), L("webDiagDoctorConfirm")].joined(separator: "\n")
            #else
            return name + "\n" + L("mobileDownloadDiagManual")
            #endif
        case .retry: return L("mobileDownloadDiagRetry", ["name": name])
        case let .repair(check, _):
            guard let repair = check.repair else { return L("downloadDiagUnknown") }
            return [L(DiagnosticsLogic.actionKey(repair.action)), repair.target,
                    L("mobileDownloadDiagRepair", ["name": name])].joined(separator: "\n")
        }
    }

    private func perform(_ action: Prompt, _ context: DiagnosticScope) {
        guard context.matches(container), !tools.isBusy, !model.busy, !model.accessDenied else { return }
        switch action {
        case .tools: tools.run(container: container, scope: context)
        case let .repair(check, tag): tools.repair(check, tag: tag, container: container, scope: context)
        case let .retry(code): model.retry(code: code, container: container)
        }
    }

    static func deviceRowID(_ id: MobileCheckID) -> String { "diagnostics.device.\(id.rawValue)" }
}

extension DiagnosticsPage {
    /// 设置搜索索引：运行 / 复制报告、各设备检查、日志行（主机检查项取决于运行结果，不入索引）。
    static func searchEntries(_ ctx: SettingsSearchContext) -> [SettingsEntry] {
        let name = L("downloadDiagTitle")
        var entries = [
            SettingsEntry(
                id: "diagnostics.quick", route: .diagnostics, title: L("downloadDiagQuick"), detail: L("mobileDownloadDiagDesc"),
                breadcrumb: name, symbol: "stethoscope"
            ),
            SettingsEntry(
                id: "diagnostics.run", route: .diagnostics, title: L("doctorRun"), detail: L("mobileDiagDesc"),
                breadcrumb: name, symbol: "stethoscope"
            ),
            SettingsEntry(
                id: "diagnostics.copy", route: .diagnostics, title: L("doctorCopyReport"), detail: "",
                breadcrumb: name, symbol: "stethoscope"
            ),
        ]
        let device = "\(name) › \(L("mobileDiagSectionDevice"))"
        for id in MobileCheckID.allCases {
            entries.append(SettingsEntry(
                id: deviceRowID(id), route: .diagnostics, title: L(id.titleKey), detail: "",
                breadcrumb: device, symbol: "iphone"
            ))
        }
        entries += LogsSection.searchEntries(ctx, route: .diagnostics, breadcrumb: "\(name) › \(L("mobileLogsTitle"))")
        return entries
    }

}

private nonisolated struct DiagnosticSummaryDocument: FileDocument {
    static var readableContentTypes: [UTType] { [.plainText] }
    let data: Data

    init(_ summary: String) { data = Data(summary.utf8) }

    init(configuration: ReadConfiguration) throws {
        guard let contents = configuration.file.regularFileContents else { throw CocoaError(.fileReadCorruptFile) }
        data = contents
    }

    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper {
        FileWrapper(regularFileWithContents: data)
    }
}

// MARK: - 检查行

/// 一条检查：标题 + 级别徽标（图标 + 文字）、详情、可展开处理建议、可选修复按钮。
private struct DiagnosticsCheckRow: View {
    let title: String
    let subtitle: String?
    let detail: String
    let level: DiagnosticLevel
    let hint: String
    let repairTitle: String?
    let repairBusy: Bool
    let repairDisabled: Bool
    let onRepair: () -> Void

    @State private var hintExpanded = false
    @State private var targetExpanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            LeadingTrailingRow(alignment: .firstTextBaseline, spacing: 8) {
                titleBlock
            } trailing: {
                DiagnosticsLevelBadge(level: level)
            }
            if !detail.isEmpty {
                Text(detail)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            if !hint.isEmpty {
                DisclosureGroup(L("mobileDiagHowToFix"), isExpanded: $hintExpanded) {
                    Text(hint)
                        .font(.footnote)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.top, 4)
                }
                .font(.footnote.weight(.medium))
                .fluxAnimation(.smooth, value: hintExpanded)
            }
            if let repairTitle {
                Button(action: onRepair) {
                    HStack(spacing: 8) {
                        if repairBusy { ProgressView() }
                        Text(repairBusy ? L("doctorRepairing") : repairTitle)
                    }
                    .frame(minHeight: 44, alignment: .leading)
                    .contentShape(.rect)
                }
                .buttonStyle(.borderless)
                .disabled(repairDisabled || repairBusy)
            }
        }
        .accessibilityElement(children: .contain)
    }

    private var titleBlock: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
            if let subtitle {
                Text(verbatim: subtitle)
                    .font(.fluxMono)
                    .foregroundStyle(.secondary)
                    .lineLimit(targetExpanded ? nil : 1).truncationMode(.middle)
                    .onLongPressGesture { targetExpanded.toggle() }
            }
        }
    }
}

/// 级别徽标：图标 + 文字（状态不只靠颜色）。
private struct DiagnosticsLevelBadge: View {
    let level: DiagnosticLevel

    var body: some View {
        let (tone, symbol): (BadgeTone, String) = switch level {
        case .ok: (.success, "checkmark.circle.fill")
        case .warn: (.warning, "exclamationmark.triangle.fill")
        case .error: (.failure, "xmark.octagon.fill")
        case .info, .unknown: (.neutral, "info.circle.fill")
        }
        StatusBadge(text: L(DiagnosticsLogic.levelKey(level)), tone: tone, systemImage: symbol)
    }
}
