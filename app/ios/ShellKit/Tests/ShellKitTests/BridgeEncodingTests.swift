import Foundation
import Testing

@testable import ShellKit

struct BridgeFailureTests {
    @Test func messageSurvivesEncoding() throws {
        let failure = BridgeFailure(
            .unavailable, "\"NAS\" 不可达\n第二行 \\", detail: .init(reason: "rpcReplyLost", retryable: true)
        )
        let decoded = try JSONValue(json: Data(failure.jsonText.utf8))
        #expect(
            decoded == [
                "code": "unavailable", "message": "\"NAS\" 不可达\n第二行 \\",
                "data": ["reason": "rpcReplyLost", "retryable": true],
            ]
        )
    }

    private let texts = ShellTexts(
        language: "zh",
        table: ["appStorageFull": "空间不足", "appShareFolder": "“{name}”是文件夹", "logExportFailed": "日志导出失败"]
    )

    /// 界面有 `text` 就原样显示，没有就按错误码说明：空的 `text` 会显示成空白。
    @Test func shownTextIsSeparateFromTheLoggedMessage() throws {
        #expect(
            texts.failure(.unsupported, .appShareFolder, ["name": "照片"]).json == [
                "code": "unsupported", "message": "appShareFolder", "text": "“照片”是文件夹",
            ])
        #expect(
            texts.failure(.unavailable, .logExportFailed, cause: "HTTP 502", detail: .init(reason: nil, retryable: true)).json == [
                "code": "unavailable", "message": "logExportFailed: HTTP 502", "text": "日志导出失败",
                "data": ["reason": .null, "retryable": true],
            ])
        #expect(BridgeFailure(.notFound, "host not found").json == ["code": "notFound", "message": "host not found"])
        #expect(
            texts.failure(.unavailable, .logExportFailed, detail: .init(reason: "r", retryable: false)).json(name: "a.zip") == [
                "name": "a.zip", "code": "unavailable", "message": "logExportFailed", "text": "日志导出失败",
                "data": ["reason": "r", "retryable": false],
            ])
    }

    @Test(arguments: [
        CocoaError(.fileWriteOutOfSpace), POSIXError(.ENOSPC), POSIXError(.EDQUOT),
        CocoaError(.fileWriteUnknown, userInfo: [NSUnderlyingErrorKey: POSIXError(.ENOSPC)]),
        NSError(
            domain: NSURLErrorDomain, code: NSURLErrorCannotWriteToFile,
            userInfo: [NSUnderlyingErrorKey: CocoaError(.fileWriteOutOfSpace)]),
    ] as [any Error])
    func aFullDiskIsAlwaysNamed(error: any Error) {
        let system = BridgeFailure.wrap(error)
        #expect(system.code == .ioError)
        #expect(system.text == CocoaError(.fileWriteOutOfSpace).localizedDescription)
        // 即使调用处给了笼统的说明。
        #expect(texts.failure(error, .logExportFailed).text == "空间不足")
        #expect(texts.failure(error).text == "空间不足")
    }

    /// 系统写好的句子可以显示，但里面有文件名，不进日志。
    @Test func systemSentencesAreShownAndNotLogged() throws {
        let missing = FileManager.default.temporaryDirectory.appendingPathComponent("secret-\(UUID().uuidString)")
        let error = try #require(throws: CocoaError.self) { try Data(contentsOf: missing) }
        let failure = BridgeFailure.wrap(error)
        #expect(failure.text == error.localizedDescription)
        #expect(failure.message == "NSCocoaErrorDomain 260 <- NSPOSIXErrorDomain 2")
        #expect(texts.failure(error, .logExportFailed).text == "日志导出失败")
        #expect(texts.failure(error, .logExportFailed).message == failure.message)
    }

    @Test func otherErrorsAreOnlyLogged() {
        #expect(BridgeFailure.wrap(POSIXError(.EIO)).text == nil)
        #expect(BridgeFailure.wrap(URLError(.badURL)).text == nil)
    }

    /// 诊断页承诺报告不含文件名与主机地址，用户会直接贴到公开的 issue。
    @Test func hostAnswersStayOutOfTheReport() throws {
        let inUse = #"{"code":"conflict","retryable":false,"reason":"taskFilesInUse"}"#
        let deletion = BridgeFailure(
            .conflict, "cannot delete /volume1/downloads/Secret Show/episode 1.mkv: used by another task",
            detail: try .init(protocolJSON: inUse))
        let certificate = BridgeFailure(
            .unavailable,
            "invalid peer certificate: certificate not valid for name \"nas.example.com\"; certificate is only valid for \"home.example.org\"",
            detail: .init(reason: nil, retryable: true))
        #expect(deletion.publicSummary == "conflict taskFilesInUse")
        #expect(certificate.publicSummary == "unavailable")

        let report = DiagnosticReport.text(facts: [], log: [deletion.publicSummary, certificate.publicSummary])
        for secret in ["volume1", "Secret", "episode", "mkv", "example", "nas", "home"] { #expect(!report.contains(secret)) }
    }

    @Test func localFileErrorsStayOutOfTheReport() throws {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("Secret Show \(UUID().uuidString).mkv")
        let error = try #require(throws: CocoaError.self) { try FileManager.default.removeItem(at: file) }
        // 换成给用户看的说明之后，系统的错误码仍要留在日志里。
        for failure in [BridgeFailure.wrap(error), texts.failure(error, .appShareFolder, ["name": file.lastPathComponent])] {
            #expect(failure.publicSummary == "notFound NSCocoaErrorDomain 4 <- NSPOSIXErrorDomain 2")
        }
    }

    /// `core.invoke` 的失败：协议的错误数据一个字段都不能丢，外壳不读的 TSX 也要用。
    @Test func protocolErrorDataReachesTheInterfaceWhole() throws {
        let data = #"{"code":"conflict","retryable":true,"field":"saveDir","revision":7,"reason":"revisionConflict"}"#
        let failure = BridgeFailure(.conflict, "stale", detail: try .init(protocolJSON: data))
        #expect(
            try JSONValue(json: Data(failure.jsonText.utf8)) == [
                "code": "conflict", "message": "stale",
                "data": [
                    "code": "conflict", "retryable": true, "field": "saveDir", "revision": 7, "reason": "revisionConflict",
                ],
            ])
        #expect(failure.detail?.reason == "revisionConflict")
        #expect(failure.detail?.retryable == true)
    }

    /// 没有发出的请求与丢了回执的请求错误码相同，只差一个标记：前者可以让用户重发，后者不行。
    @Test func unsentRequestsMayBeRepeated() throws {
        func failure(_ code: BridgeFailure.Code, _ data: String) throws -> BridgeFailure {
            BridgeFailure(code, "", detail: try .init(protocolJSON: data))
        }
        let lost = try failure(.unavailable, #"{"code":"unavailable","retryable":true}"#)
        let unsent = try failure(.unavailable, #"{"code":"unavailable","retryable":true,"dispatchNotDelivered":true}"#)
        #expect(CaptureDelivery.isCreateUncertain(lost, isRemote: true))
        #expect(!CaptureDelivery.isCreateUncertain(unsent, isRemote: true))

        let refused = try failure(.cancelled, #"{"code":"cancelled","retryable":false,"dispatchNotDelivered":true}"#)
        #expect(!CaptureDelivery.isDispatchUncertain(refused))
    }

    /// TSX 用有没有 `data` 区分外壳自身的错误与核心的错误。
    @Test func shellErrorsCarryNoData() throws {
        let decoded = try JSONValue(json: Data(BridgeFailure.cancelled.jsonText.utf8))
        #expect(decoded.objectValue?["code"] == "cancelled")
        #expect(decoded.objectValue?.keys.contains("data") == false)
    }

    /// 用真实的文件操作产生错误：系统给出的错误码才算数。
    @Test func fileErrorsKeepTheirMeaning() throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try files.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: root) }
        let locked = root.appendingPathComponent("locked", isDirectory: true)
        try files.createDirectory(at: locked, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o500])

        #expect(code { _ = try Data(contentsOf: root.appendingPathComponent("missing")) } == .notFound)
        #expect(code { try files.removeItem(at: root.appendingPathComponent("missing")) } == .notFound)
        #expect(code { try Data().write(to: locked.appendingPathComponent("new")) } == .permissionDenied)
        #expect(code { try files.createDirectory(at: locked, withIntermediateDirectories: false) } == .conflict)
        #expect(code { try files.copyItem(at: locked, to: locked) } == .conflict)
        #expect(code { _ = try Data(contentsOf: root) } == .ioError)
    }

    @Test func cancellationIsNotReportedAsAnError() {
        #expect(BridgeFailure.wrap(CancellationError()) == .cancelled)
        #expect(BridgeFailure.wrap(CocoaError(.userCancelled)).code == .cancelled)
    }

    private func code(_ body: () throws -> Void) -> BridgeFailure.Code? {
        do {
            try body()
            return nil
        } catch {
            return BridgeFailure.wrap(error).code
        }
    }
}

struct JSONValueTests {
    /// Foundation 把 `true` 与 `1` 都给成 `NSNumber`；混淆后布尔偏好会变成数字。
    @Test func booleansAndNumbersStayApart() throws {
        let value = try JSONValue(json: Data(#"[true, 1, false, 0, 1.5]"#.utf8))
        #expect(value == [true, 1, false, 0, .double(1.5)])
        #expect(try value.jsonText() == "[true,1,false,0,1.5]")
    }

    @Test func largeIntegersKeepEveryDigit() throws {
        let value = try JSONValue(json: Data("9223372036854775807".utf8))
        #expect(value == .int(.max))
        #expect(try value.jsonText() == "9223372036854775807")
    }

    /// `core.invoke` 的结果可以是标量或 `null`。
    @Test func scalarsAreCompleteDocuments() throws {
        #expect(try JSONValue(json: Data("null".utf8)) == .null)
        #expect(try JSONValue(json: Data(#""a""#.utf8)) == "a")
        #expect(try JSONValue.null.jsonText() == "null")
        #expect(try JSONValue.string("a/b").jsonText() == #""a/b""#)
    }

    @Test func nonJSONObjectsAreRejected() {
        #expect(JSONValue(["date": Date()]) == nil)
        #expect(JSONValue(Data()) == nil)
    }
}

struct CallArgumentsTests {
    @Test func missingArgumentsAreAnEmptyObject() throws {
        #expect(try CallArguments(nil).optionalString("a") == nil)
        #expect(try CallArguments(.null).optionalString("a") == nil)
        #expect(throws: BridgeFailure.self) { try CallArguments("text") }
    }

    @Test func emptyRequiredTextCountsAsMissing() throws {
        let arguments = try CallArguments(["id": "", "text": ""])
        #expect(throws: BridgeFailure.invalid("id is required")) { try arguments.string("id") }
        #expect(try arguments.text("text").isEmpty)
    }

    /// 参数里有访问密钥与 Cookie，错误消息会进日志与界面。
    @Test func errorsNeverEchoTheValue() throws {
        let arguments = try CallArguments(["accessKey": 40_961])
        let failure = #expect(throws: BridgeFailure.self) { try arguments.string("accessKey") }
        #expect(failure?.code == .invalidArgument)
        #expect(failure?.message.contains("40961") == false)
    }
}
