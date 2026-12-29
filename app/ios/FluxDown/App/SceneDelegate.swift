import UIKit

/// 一个窗口。iPad 可以开多个，各有自己的界面，共用同一个外壳。
final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private var host: NshHost?

    func scene(_ scene: UIScene, willConnectTo _: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let shell = Shell.shared
        let host = NshHost(shell: shell)
        let window = UIWindow(windowScene: scene)
        // 首帧底色与系统面板都跟随应用内选定的外观。界面在窗口显示时才进层级，由它来设就晚了。
        window.overrideUserInterfaceStyle = shell.prefs.current.interfaceStyle
        window.rootViewController = InterfaceViewController(host)
        self.host = host
        self.window = window
        window.makeKeyAndVisible()
        open(options.urlContexts)
    }

    func sceneWillEnterForeground(_: UIScene) { host?.setVisible(true) }

    func sceneDidBecomeActive(_: UIScene) { host?.markUsed() }

    func sceneDidEnterBackground(_: UIScene) { host?.setVisible(false) }

    func sceneDidDisconnect(_: UIScene) {
        host?.close()
        host = nil
        window = nil
    }

    func scene(_: UIScene, openURLContexts contexts: Set<UIOpenURLContext>) { open(contexts) }

    private func open(_ contexts: Set<UIOpenURLContext>) {
        if !contexts.isEmpty { Shell.shared.openedURLs.send(Array(contexts)) }
    }
}

/// 铺满窗口的 NSH 界面。安全区、键盘、分屏尺寸由 NSH 按视图边界处理，这里不加任何边距。
final class InterfaceViewController: UIViewController {
    private let host: NshHost

    init(_ host: NshHost) {
        self.host = host
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder _: NSCoder) { fatalError("not used") }

    override func viewDidLoad() {
        super.viewDidLoad()
        // 首帧之前与启动画面同色，不闪白。
        view.backgroundColor = UIColor(named: "LaunchBackground")
        host.view.frame = view.bounds
        host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(host.view)
        host.load()
    }

    override var preferredStatusBarStyle: UIStatusBarStyle { NshHost.statusBarStyle }
    override var prefersStatusBarHidden: Bool { NshHost.isStatusBarHidden }
    override var preferredStatusBarUpdateAnimation: UIStatusBarAnimation { NshHost.statusBarAnimation }
    override var supportedInterfaceOrientations: UIInterfaceOrientationMask {
        NshHost.orientations ?? super.supportedInterfaceOrientations
    }
}
