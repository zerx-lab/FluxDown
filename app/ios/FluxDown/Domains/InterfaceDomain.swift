import ShellKit
import os

/// 界面自身：就绪声明与日志。
final class InterfaceDomain: ShellDomain {
    init(_: Shell) {}

    func register(_ calls: CallTable) {
        calls.on(.appReady) { request in
            guard request.isCurrent else { throw BridgeFailure.cancelled }
            request.interface.markReady()
            return .null
        }
        // TSX 保证内容不含 URL 查询、Cookie 与密钥。
        calls.on(.logWrite) { request in
            let message = String(try request.arguments.string("message").prefix(2000))
            switch try request.arguments.string("level") {
            case "warn": ShellLog.interface.warning("\(message, privacy: .public)")
            case "error": ShellLog.interface.error("\(message, privacy: .public)")
            default: throw BridgeFailure.invalid("level must be warn or error")
            }
            return .null
        }
    }
}
