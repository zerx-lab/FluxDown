import FluxDomain
import FluxUI
import SwiftUI

nonisolated struct CaptureDeviceRuleList: Equatable {
    nonisolated struct Row: Identifiable {
        let id: Int
        let rule: CaptureDeviceRule
    }

    let wire: String
    private var lines: [Substring] { wire.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) }

    var rows: [Row] {
        lines.enumerated().compactMap { index, line in
            CaptureDeviceRule.parseLine(line).map { Row(id: index, rule: $0) }
        }
    }

    func appending(_ rule: CaptureDeviceRule) -> String {
        if wire.isEmpty { return rule.wireLine }
        return wire + (wire.last?.isNewline == true ? "" : "\n") + rule.wireLine
    }

    func replacing(_ row: Row, from original: Self, with replacement: CaptureDeviceRule?) -> String? {
        // Guard the ordered preference, not just the index: duplicate rule lines can shift into the same slot.
        guard self == original else { return nil }
        var next = lines
        if let replacement {
            next[row.id] = Substring(replacement.wireLine)
        } else {
            next.remove(at: row.id)
        }
        return next.joined(separator: "\n")
    }
}

struct CaptureDeviceRulesSection: View {
    @Environment(AppContainer.self) private var container
    @Environment(ConfigEditor.self) private var editor
    @State private var draft: Draft?
    @State private var sections = AgentSections()

    private struct Draft: Identifiable {
        let id = UUID()
        let row: CaptureDeviceRuleList.Row?
        let original: CaptureDeviceRuleList
        let sessionGeneration: UInt64
    }

    private var ruleList: CaptureDeviceRuleList {
        CaptureDeviceRuleList(wire: editor.form.string(CaptureDeviceRule.preferenceKey))
    }

    private var canWrite: Bool {
        !editor.isReadOnly && editor.optimistic[CaptureDeviceRule.preferenceKey] == nil
    }

    var body: some View {
        let state = container.store.state
        let live = state.connection == .live
        let targets = DeviceRules.dispatchTargets(
            cloud: state.cloudDevices, link: state.linkDevices,
            cloudPresenceKnown: CloudPresence.isKnown(sections.connection(state), localReady: live),
            localReady: live, mergePaired: false
        )
        let current = ruleList
        let generation = container.sessionGeneration
        Section {
            SettingsText(title: L("captureDeviceRules"), detail: L("captureDeviceRulesDesc"), synced: false)
                .settingsRow(CaptureDeviceRule.preferenceKey, failureKey: CaptureDeviceRule.preferenceKey)
            ForEach(current.rows) { row in
                Button {
                    draft = Draft(row: row, original: current, sessionGeneration: generation)
                } label: {
                    LabeledContent(row.rule.suffix) {
                        Text(deviceName(row.rule.targetId, in: targets))
                            .truncationMode(.middle)
                    }
                    .font(.callout)
                    .lineLimit(1)
                }
                .swipeActions {
                    Button(L("delete"), systemImage: FluxSymbol.delete, role: .destructive) {
                        let editing = Draft(row: row, original: current, sessionGeneration: generation)
                        if !apply(editing, replacement: nil), isStale(editing) {
                            container.toasts.show(text: L("localServiceConflict"), tone: .warning)
                        }
                    }
                }
            }
            Button(L("captureDeviceRuleAdd"), systemImage: "plus") {
                draft = Draft(row: nil, original: current, sessionGeneration: generation)
            }
            .disabled(targets.isEmpty)
        } footer: {
            if targets.isEmpty { Text(L("captureDeviceRuleNoDevices")) }
        }
        .disabled(!canWrite)
        .sheet(item: $draft) { editing in
            ruleEditor(editing, targets: targets)
        }
    }

    private func ruleEditor(_ editing: Draft, targets: [DispatchTarget]) -> some View {
        CaptureDeviceRuleEditor(
            editing: editing.row != nil, initialSuffix: editing.row?.rule.suffix ?? "",
            initialTarget: editing.row?.rule.targetId ?? "", targets: targets, isStale: { isStale(editing) },
            canWrite: { canWrite }, onCancel: { draft = nil }, onSave: { suffix, target in
                if apply(editing, replacement: CaptureDeviceRule(suffix: suffix, targetId: target)) { draft = nil }
            }, onDelete: editing.row.map { _ in { if apply(editing, replacement: nil) { draft = nil } } }
        )
    }

    private func deviceName(_ id: String, in targets: [DispatchTarget]) -> String {
        targets.first(where: { $0.id == id })?.name ?? L("captureRoutingDeviceUnavailable")
    }

    private func isStale(_ editing: Draft) -> Bool {
        editing.sessionGeneration != container.sessionGeneration || (editing.row != nil && ruleList != editing.original)
    }

    private func apply(_ editing: Draft, replacement: CaptureDeviceRule?) -> Bool {
        guard canWrite, editing.sessionGeneration == container.sessionGeneration else { return false }
        let current = ruleList
        let wire: String
        if let row = editing.row {
            guard let updated = current.replacing(row, from: editing.original, with: replacement) else { return false }
            wire = updated
        } else if let replacement {
            wire = current.appending(replacement)
        } else {
            return false
        }
        editor.set(CaptureDeviceRule.preferenceKey, wire, immediate: true)
        return true
    }
}

private struct CaptureDeviceRuleEditor: View {
    @State private var suffix: String
    @State private var targetId: String
    let editing: Bool
    let targets: [DispatchTarget]
    let isStale: () -> Bool
    let canWrite: () -> Bool
    let onCancel: () -> Void
    let onSave: (String, String) -> Void
    let onDelete: (() -> Void)?

    init(
        editing: Bool, initialSuffix: String, initialTarget: String, targets: [DispatchTarget],
        isStale: @escaping () -> Bool, canWrite: @escaping () -> Bool,
        onCancel: @escaping () -> Void, onSave: @escaping (String, String) -> Void, onDelete: (() -> Void)?
    ) {
        _suffix = State(initialValue: initialSuffix)
        _targetId = State(initialValue: initialTarget.isEmpty ? targets.first?.id ?? "" : initialTarget)
        self.editing = editing
        self.targets = targets
        self.isStale = isStale
        self.canWrite = canWrite
        self.onCancel = onCancel
        self.onSave = onSave
        self.onDelete = onDelete
    }

    var body: some View {
        let normalized = CaptureDeviceRule.normalizeSuffix(suffix)
        let stale = isStale()
        let disabled = stale || !canWrite()
        NavigationStack {
            Form {
                if stale {
                    Banner(text: L("localServiceConflict"), tone: .warning, slim: true)
                }
                Section {
                    TextField(L("captureDeviceRuleExtension"), text: $suffix, prompt: Text(verbatim: "jpg, png, webp"))
                        .font(.callout.monospaced())
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                } footer: {
                    if !suffix.isEmpty, normalized == nil { Text(L("captureDeviceRuleExtensionInvalid")) }
                }
                .disabled(disabled)
                Picker(L("captureDeviceRuleTarget"), selection: $targetId) {
                    if !targets.contains(where: { $0.id == targetId }) {
                        Text(L("captureRoutingDeviceUnavailable")).tag(targetId)
                    }
                    ForEach(targets) { target in
                        Text(target.name).lineLimit(1).truncationMode(.middle).tag(target.id)
                    }
                }
                .disabled(disabled)
                if let onDelete {
                    Button(L("delete"), role: .destructive, action: onDelete)
                        .disabled(disabled)
                }
            }
            .navigationTitle(L(editing ? "captureDeviceRuleEdit" : "captureDeviceRuleAdd"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L("cancel"), action: onCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L("proxyRuleSave")) {
                        guard let normalized, targets.contains(where: { $0.id == targetId }) else { return }
                        onSave(normalized, targetId)
                    }
                    .disabled(disabled || normalized == nil || !targets.contains { $0.id == targetId })
                }
            }
        }
    }
}
