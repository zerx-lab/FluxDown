import CoreBindings
import Foundation
import ShellKit
import UIKit

/// 进程内唯一的 Rust 核心，首次使用时创建。错误统一转成 `BridgeFailure`。
final class CoreClient {
    private var core: FluxCore?

    /// 启动本机引擎（只启动一次，之后复用）并返回连到它的会话。
    func openLocal() async throws(BridgeFailure) -> HostSession {
        do {
            try LocalPaths.prepare()
            let config = LocalHostConfig(
                dataDir: LocalPaths.data.path, externalLogDir: nil, saveDir: LocalPaths.documents.path,
                platform: "ios", deviceName: UIDevice.current.name
            )
            return try await shared().openLocal(config: config)
        } catch {
            throw BridgeFailure(core: error)
        }
    }

    /// 连接、鉴权、握手并取得首个快照后才返回。
    func openRemote(endpoint: String, accessKey: String) async throws(BridgeFailure) -> HostSession {
        do {
            return try await shared().openRemote(endpoint: endpoint, accessKey: accessKey)
        } catch {
            throw BridgeFailure(core: error)
        }
    }

    /// 只用来更新主机的连接：协议版本不同、打不开会话时用。
    func openHostUpdate(endpoint: String, accessKey: String) async throws(BridgeFailure) -> HostUpdateLink {
        do {
            return try await shared().openHostUpdate(endpoint: endpoint, accessKey: accessKey)
        } catch {
            throw BridgeFailure(core: error)
        }
    }

    /// 退到后台时本机引擎暂停对已配对设备的周期探测；下载不受影响。引擎没启动时无作用。
    func setForeground(_ foreground: Bool) async throws(BridgeFailure) {
        guard let core else { return }
        do {
            try await core.setForeground(foreground: foreground)
        } catch {
            throw BridgeFailure(core: error)
        }
    }

    private func shared() throws -> FluxCore {
        if let core { return core }
        let created = try FluxCore()
        core = created
        return created
    }
}

extension BridgeFailure {
    /// 核心给出的错误：协议错误保留错误码、原因与可否重试，界面据此选文案。
    nonisolated init(core error: any Error) {
        switch error {
        case let InvokeError.Failed(code, detail, data):
            do {
                self.init(Code(code), detail, detail: try Detail(protocolJSON: data))
            } catch {
                // 核心给出的一定是合法 JSON；真解不开也保住错误码。
                self.init(Code(code), detail)
            }
        case let FluxError.Rpc(code, reason, retryable, detail, _):
            self.init(Code(code), detail, detail: Detail(reason: reason, retryable: retryable))
        case let FluxError.Transport(detail):
            self.init(.unavailable, detail, detail: Detail(reason: nil, retryable: true))
        case FluxError.Closed:
            // 会话被关闭或替换。不用 `cancelled`：那是用户取消，界面不会提示。
            self.init(.unavailable, "session is closed", detail: Detail(reason: nil, retryable: true))
        default:
            self = .wrap(error)
        }
    }
}

extension BridgeFailure.Code {
    fileprivate nonisolated init(_ code: ErrorCodeDto) {
        self = switch code {
        case .protocolIncompatible: .protocolIncompatible
        case .unauthorized: .unauthorized
        case .invalidArgument: .invalidArgument
        case .notFound: .notFound
        case .conflict: .conflict
        case .unavailable: .unavailable
        case .timeout: .timeout
        case .cancelled: .cancelled
        case .unsupported: .unsupported
        case .internal: .internal
        }
    }
}
