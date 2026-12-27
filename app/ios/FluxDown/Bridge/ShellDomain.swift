import ShellKit
import UIKit

/// 领域：一组相关的桥接调用，以及它们要用的系统能力。
///
/// - 进程内每个领域一个实例，与界面有几个、在不在都无关。在 `Domains.swift` 加一行即接入。
/// - 领域只依赖 `Shell`，互不引用。
/// - `init` 里订阅状态变化，`register` 里登记调用。
protocol ShellDomain: AnyObject {
    init(_ shell: Shell)

    func register(_ calls: CallTable)

    /// 一个界面的 TSX 状态没有了：窗口关闭，或界面引擎重新载入。释放它名下的资源。
    func interfaceDidReset(_ interface: NshHost)
}

extension ShellDomain {
    func interfaceDidReset(_: NshHost) {}
}

/// 一次桥接调用。
struct HostRequest {
    let arguments: CallArguments
    /// 发起调用的界面：系统面板从它弹出，它打开的会话归它所有。
    let interface: NshHost
    /// 调用到达时的 `NshHost.generation`。
    let generation: Int

    /// 发起调用的那份界面还在。处理函数排队执行，中途也会等待，期间窗口可能关闭、界面可能重新载入。
    ///
    /// 把会话、令牌、常亮等记到界面名下之前先看这里；已经不在就放弃并抛 `cancelled`，否则没有人来释放。
    var isCurrent: Bool { interface.generation == generation }

    /// 用来弹出系统面板的控制器。
    func presenter() throws(BridgeFailure) -> UIViewController {
        guard let presenter = interface.presenter else { throw BridgeFailure(.unavailable, "the interface has no window") }
        return presenter
    }
}

/// 调用名 → 处理函数。没有登记的调用由 `NshHost` 统一回 `unsupported`。
final class CallTable {
    /// 返回值就是 TSX 收到的结果，没有结果返回 `.null`。抛出的错误经 `BridgeFailure.wrap` 编码；
    /// 用户取消抛 `BridgeFailure.cancelled`。
    typealias Handler = (HostRequest) async throws -> JSONValue

    private var handlers: [HostCall: Handler] = [:]

    func on(_ call: HostCall, _ handler: @escaping Handler) {
        precondition(handlers[call] == nil, "\(call.rawValue) is registered twice")
        handlers[call] = handler
    }

    subscript(call: HostCall) -> Handler? { handlers[call] }

    var registered: Set<HostCall> { Set(handlers.keys) }
}
