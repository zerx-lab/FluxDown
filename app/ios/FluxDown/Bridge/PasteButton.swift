import NativeShell
import ShellKit
import UIKit

/// 原生组件 `fluxdown.paste`（CONTRACT §3.6）：系统粘贴按钮。用户点它就是允许读取，系统不再询问。
///
/// 文字、图标与读屏名称都由系统给出。剪贴板里没有文字或链接时，系统把按钮置灰。
final class PasteButton: NshComponent {
    static let name = "fluxdown.paste"

    let view: UIView
    private let content: PasteButtonView

    init(_ context: NshComponentContext) {
        content = PasteButtonView(
            onSize: { context.setSize($0) },
            onReading: { context.emit("reading", [String: Any]()) },
            onPaste: { context.emit("paste", ["text": JSONValue(optional: $0).foundation]) }
        )
        view = content
    }

    func setProp(_ name: String, _ value: Any?) {
        content.style.set(name, JSONValue(value) ?? .null)
    }
}

/// 装着 `UIPasteControl` 的容器，也是粘贴的接收者。
private final class PasteButtonView: UIView {
    /// 触控区的最小边长。
    private static let minEdge: CGFloat = 44
    /// 新按钮的内容由系统另行绘制，要过几帧才出现；这段时间旧按钮盖在上面。
    private static let handover = Duration.milliseconds(150)

    var style = PasteButtonStyle() {
        // 属性逐个送来，等到这一轮布局再一起生效，换一次主题只重建一次。
        didSet {
            guard style != oldValue else { return }
            setNeedsLayout()
            // 大小随它变：还没显示时立刻重报，界面首次排版就用对的宽度。
            if style.display != oldValue.display, !isShown {
                rebuild()
                reportSize()
            }
        }
    }

    private let onSize: (CGSize) -> Void
    private let onReading: () -> Void
    private let onPaste: (String?) -> Void
    private var control: UIPasteControl
    private var shownStyle = PasteButtonStyle()
    /// 当前按钮已经在屏幕上。属性在创建之后才送来，第一次布局前的默认外观不该让人看见。
    private var isShown = false
    /// 正在让位的旧按钮。
    private var retiring: UIPasteControl?
    private var reportedSize = CGSize.zero

    init(onSize: @escaping (CGSize) -> Void, onReading: @escaping () -> Void, onPaste: @escaping (String?) -> Void) {
        self.onSize = onSize
        self.onReading = onReading
        self.onPaste = onPaste
        control = Self.makeControl(PasteButtonStyle())
        super.init(frame: .zero)
        let accepted = UIPasteConfiguration(forAccepting: NSString.self)
        accepted.addTypeIdentifiers(forAccepting: NSURL.self)
        pasteConfiguration = accepted
        control.target = self
        addSubview(control)
        // 没给宽高时，容器的大小取自这里；不报就是 0，也就不会有布局。
        reportSize()
        registerForTraitChanges([UITraitPreferredContentSizeCategory.self]) { (view: Self, _) in view.setNeedsLayout() }
    }

    @available(*, unavailable)
    required init?(coder _: NSCoder) { fatalError("not used") }

    // MARK: - 外观

    override func layoutSubviews() {
        super.layoutSubviews()
        // 让位期间又变了：等旧的撤走再重建，见 `retire`。
        if style != shownStyle, retiring == nil { rebuild() }
        control.frame = bounds
        retiring?.frame = bounds
        isShown = window != nil
        reportSize()
    }

    /// `UIPasteControl` 的外观只能在创建时给。
    private func rebuild() {
        let old = control
        shownStyle = style
        // 图标大过按钮时系统不画内容，只剩底色。与应用里其他图标一样，不随字号放大。
        maximumContentSizeCategory = style.display == .icon ? .large : nil
        control = Self.makeControl(style)
        control.target = self
        guard isShown, window != nil else {
            old.removeFromSuperview()
            addSubview(control)
            return
        }
        control.accessibilityElementsHidden = true
        insertSubview(control, belowSubview: old)
        retiring = old
        Task { [weak self] in await self?.retire(old) }
    }

    /// 撤走旧按钮，焦点交给新的。手指还按着它时先不撤，否则这次点按会丢。
    private func retire(_ old: UIPasteControl) async {
        repeat {
            do { try await Task.sleep(for: Self.handover) } catch { break }
        } while old.isTracking

        let hadReaderFocus = (UIAccessibility.focusedElement(using: nil) as? UIView)?.isDescendant(of: old) ?? false
        let hadFocus = old.isFocused
        let wasFirstResponder = old.isFirstResponder
        control.accessibilityElementsHidden = false
        old.removeFromSuperview()
        retiring = nil
        if wasFirstResponder { control.becomeFirstResponder() }
        if hadFocus {
            setNeedsFocusUpdate()
            updateFocusIfNeeded()
        }
        if hadReaderFocus { UIAccessibility.post(notification: .layoutChanged, argument: control) }
        if style != shownStyle { setNeedsLayout() }
    }

    override var preferredFocusEnvironments: [any UIFocusEnvironment] { [control] }

    private static func makeControl(_ style: PasteButtonStyle) -> UIPasteControl {
        let configuration = UIPasteControl.Configuration()
        configuration.displayMode = switch style.display {
        case .full: .iconAndLabel
        case .icon: .iconOnly
        }
        configuration.baseBackgroundColor = style.background.map(UIColor.init)
        configuration.baseForegroundColor = style.foreground.map(UIColor.init)
        if let radius = style.radius {
            configuration.cornerStyle = .fixed
            configuration.cornerRadius = radius
        }
        return UIPasteControl(configuration: configuration)
    }

    /// 随系统字号与语言变化。
    private func reportSize() {
        let natural = control.intrinsicContentSize
        let size = CGSize(
            width: max(Self.minEdge, natural.width.rounded(.up)), height: max(Self.minEdge, natural.height.rounded(.up))
        )
        guard size != reportedSize else { return }
        reportedSize = size
        onSize(size)
    }

    // MARK: - 粘贴

    override func paste(itemProviders: [NSItemProvider]) {
        onReading()
        Task {
            var items: [PastedItem] = []
            for provider in itemProviders { items.append(await Self.read(provider)) }
            onPaste(PastedItem.joined(items))
        }
    }

    private static func read(_ provider: NSItemProvider) async -> PastedItem {
        let text = await load(String.self, from: provider)
        let link = await load(URL.self, from: provider)
        // 从「文件」里复制的是本机文件的地址，不是链接。
        return PastedItem(text: text, link: link.flatMap { $0.isFileURL ? nil : $0.absoluteString })
    }

    /// 没有这种内容，或读不出来 → nil。
    private static func load<Value: _ObjectiveCBridgeable & Sendable>(
        _ type: Value.Type, from provider: NSItemProvider
    ) async -> Value? where Value._ObjectiveCType: NSItemProviderReading {
        guard provider.canLoadObject(ofClass: type) else { return nil }
        return await withCheckedContinuation { continuation in
            _ = provider.loadObject(ofClass: type) { @Sendable value, error in
                if let error { ShellLog.app.failure("paste", error) }
                continuation.resume(returning: value)
            }
        }
    }
}

