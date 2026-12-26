import ShellKit
import UIKit

/// 现有的全部 NSH 界面。iPad 每个窗口一个；都关掉后为空，此时外壳照常工作。
final class Interfaces {
    private(set) var all: [NshHost] = []
    /// 某个界面报告 `app.ready`：它从现在起能处理唤起。
    let ready = Channel<NshHost>()
    /// 某个界面进入或离开前台，新状态读它的 `isVisible`。窗口关闭不走这里，走 `ShellDomain.interfaceDidReset`。
    let visibilityChanged = Channel<NshHost>()

    private var queue: [(event: HostEvent, data: JSONValue)] = []

    /// 有没有用户看得见、能显示提示的界面。停下等重试的不算，该告诉用户的改走系统通知。
    var isVisible: Bool { all.contains { $0.isVisible && $0.phase != .stopped } }

    /// 处理唤起的界面：只在已就绪的里面选，看得见的优先，其次最近用过的。没有则为 nil。
    var target: NshHost? {
        all.filter(\.isReady).max { ($0.isVisible ? 1 : 0, $0.lastUsed) < ($1.isVisible ? 1 : 0, $1.lastUsed) }
    }

    /// 弹出系统面板的位置，用于不是由某次调用引起的面板（如通知上的「分享」）。
    var presenter: UIViewController? { (target ?? all.first(where: \.isVisible))?.presenter }

    /// 状态类事件：发给所有界面。
    func send(_ event: HostEvent, _ data: JSONValue) {
        for interface in all { interface.send(event, data) }
    }

    /// 唤起类事件（`open`）：只发给一个界面，避免两个窗口同时响应。还没有界面就绪时排队，就绪后补发。
    func deliver(_ event: HostEvent, _ data: JSONValue) {
        if let target { target.send(event, data) } else { queue.append((event, data)) }
    }

    func add(_ interface: NshHost) { all.append(interface) }

    func remove(_ interface: NshHost) { all.removeAll { $0 === interface } }

    func didBecomeReady(_ interface: NshHost) {
        let waiting = queue
        queue = []
        for item in waiting { interface.send(item.event, item.data) }
        ready.send(interface)
    }
}
