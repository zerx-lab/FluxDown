import UIKit

/// 系统分享面板：分享文件、导出日志、通知上的「分享」共用。
enum SharePanel {
    /// 弹出面板并等它关闭。返回有没有分享或保存成功；用户取消、所在窗口被关掉都是 false。
    static func share(_ items: [Any], from presenter: UIViewController) async -> Bool {
        await withCheckedContinuation { continuation in
            let result = Result(continuation)
            let panel = UIActivityViewController(activityItems: items, applicationActivities: nil)
            panel.completionWithItemsHandler = { _, completed, _, _ in result.resolve(completed) }
            // iPad 上是弹出框：没有具体按钮可指，居中且不画箭头；锚点随窗口大小变化。
            panel.popoverPresentationController?.sourceView = presenter.view
            panel.popoverPresentationController?.permittedArrowDirections = []
            presenter.present(panel, animated: true)
        }
    }

    /// 只由面板的回调持有。窗口被系统关掉时回调不会来，面板释放即视为没有分享，等待不会悬空。
    private final class Result {
        private var continuation: CheckedContinuation<Bool, Never>?

        init(_ continuation: CheckedContinuation<Bool, Never>) { self.continuation = continuation }

        func resolve(_ completed: Bool) {
            continuation?.resume(returning: completed)
            continuation = nil
        }

        deinit { continuation?.resume(returning: false) }
    }
}
