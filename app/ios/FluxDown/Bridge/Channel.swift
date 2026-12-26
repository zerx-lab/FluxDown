/// 进程内的状态变化通知。订阅者（领域）与进程同寿命，因此没有退订。
final class Channel<Value> {
    private var observers: [(Value) -> Void] = []

    func observe(_ observer: @escaping (Value) -> Void) { observers.append(observer) }

    func send(_ value: Value) {
        for observer in observers { observer(value) }
    }
}
