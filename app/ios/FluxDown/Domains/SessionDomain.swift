import ShellKit

/// CONTRACT §3.2 的会话部分。
final class SessionDomain: ShellDomain {
    private let shell: Shell

    init(_ shell: Shell) { self.shell = shell }

    func register(_ calls: CallTable) {
        let sessions = shell.sessions

        calls.on(.sessionOpen) { request in
            let id = try await sessions.open(request.arguments.string("hostId"), for: request)
            return ["sessionId": .string(id)]
        }
        calls.on(.sessionClose) { request in
            sessions.close(try request.arguments.string("sessionId"))
            return .null
        }
        calls.on(.sessionRetry) { request in
            try sessions.link(request.arguments.string("sessionId")).retryNow()
            return .null
        }
        calls.on(.coreInvoke) { request in
            let link = try sessions.link(request.arguments.string("sessionId"))
            let method = try request.arguments.string("method")
            return .string(try await link.invokeText(method, request.arguments["params"]))
        }
    }
}
