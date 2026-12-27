import Foundation
import ShellKit
import os

/// 从远端主机下载日志。
nonisolated enum LogDownload {
    enum Failure: Error {
        case rejected
        case cleartextBlocked
        case unavailable(String, retryable: Bool)
    }

    /// 主机现场打包，目录大时要等一会儿才有第一个字节。
    private static let timeout: TimeInterval = 180

    @concurrent
    static func run(_ url: URL, accessKey: String, to archive: URL) async throws {
        var request = URLRequest(url: url, timeoutInterval: timeout)
        let authorization = "Bearer \(accessKey)"
        request.setValue(authorization, forHTTPHeaderField: "Authorization")
        // 不留缓存与 Cookie。
        let session = URLSession(configuration: .ephemeral)
        defer { session.finishTasksAndInvalidate() }
        do {
            let (file, response) = try await session.download(for: request, delegate: RedirectGuard(authorization))
            let status = (response as? HTTPURLResponse)?.statusCode ?? 0
            guard (200 ..< 300).contains(status) else {
                try FileManager.default.removeItem(at: file)
                ShellLog.app.error("log download: HTTP \(status)")
                if status == 401 || status == 403 { throw Failure.rejected }
                throw Failure.unavailable("HTTP \(status)", retryable: status >= 500)
            }
            try FileManager.default.moveItem(at: file, to: archive)
        } catch let error as URLError {
            ShellLog.app.failure("log download", error)
            switch error.code {
            case .cancelled: throw CancellationError()
            case .appTransportSecurityRequiresSecureConnection: throw Failure.cleartextBlocked
            // 本机写不进去，不是主机的问题。
            case .cannotCreateFile, .cannotOpenFile, .cannotWriteToFile, .cannotCloseFile, .cannotMoveFile:
                throw CocoaError(.fileWriteUnknown, userInfo: [NSUnderlyingErrorKey: error as NSError])
            default: throw Failure.unavailable("URLError \(error.code.rawValue)", retryable: true)
            }
        }
    }

    /// 访问密钥只发给用户填的那台主机。不跟随的跳转以 3xx 状态结束，按不可用处理。
    private final class RedirectGuard: NSObject, URLSessionTaskDelegate {
        private let authorization: String

        init(_ authorization: String) { self.authorization = authorization }

        // 不用 async 形式：Swift 6.4 生成它的 Objective-C 入口时编译器会崩溃。
        func urlSession(
            _: URLSession, task: URLSessionTask, willPerformHTTPRedirection _: HTTPURLResponse, newRequest: URLRequest,
            completionHandler: @escaping @Sendable (URLRequest?) -> Void
        ) {
            guard let old = task.currentRequest?.url, let new = newRequest.url, LogExportEndpoint.allowsRedirect(from: old, to: new)
            else { return completionHandler(nil) }
            var request = newRequest
            request.setValue(authorization, forHTTPHeaderField: "Authorization")
            completionHandler(request)
        }
    }
}
