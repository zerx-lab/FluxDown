import Foundation
import Testing

@testable import ShellKit

/// 与 TSX、Android 共用的用例。
private struct FailureCase: Decodable, Sendable, CustomTestStringConvertible {
    let message: String
    /// 词条键；nil = 原样显示 `text`。
    let key: String?
    let status: Int?
    let text: String?

    var testDescription: String { message }

    static func all() throws -> [FailureCase] {
        var app = URL(filePath: #filePath)
        // app/ios/ShellKit/Tests/ShellKitTests/<本文件>
        for _ in 0..<5 { app.deleteLastPathComponent() }
        let file = app.appending(path: "src/features/task/__tests__/failure-cases.json")
        return try JSONDecoder().decode([FailureCase].self, from: Data(contentsOf: file))
    }
}

struct TaskFailureTextTests {
    /// 归类得到的词条写成「键 状态码」；固定消息与「原因不明」不带状态码，没有词条，文案就是键名。
    private let texts = ShellTexts(
        language: "en",
        table: Dictionary(
            uniqueKeysWithValues: TextKey.allCases.map(\.rawValue).filter(Self.isCause).map { ($0, "\($0) {status}") }
        )
    )

    private static func isCause(_ key: String) -> Bool { key.hasPrefix("appFail") && key != "appFailUnknown" }

    private func shown(_ key: String, _ status: Int?) -> String {
        Self.isCause(key) ? "\(key) \(status.map(String.init) ?? "")" : key
    }

    @Test(arguments: try FailureCase.all())
    private func diagnosesLikeTheInterface(_ failure: FailureCase) throws {
        let expected = try failure.key.map { shown($0, failure.status) } ?? #require(failure.text)
        #expect(TaskFailureText.reason(failure.message, includesPlugins: true, texts: texts) == expected)
    }

    /// 商店版只有插件的说明不同：不显示它写的话。
    @Test(arguments: try FailureCase.all())
    private func storeBuildOnlyHidesPluginWords(_ failure: FailureCase) {
        let expected = shown(failure.key ?? "appFailUnknown", failure.status)
        #expect(TaskFailureText.reason(failure.message, includesPlugins: false, texts: texts) == expected)
    }

    @Test func emptyPluginWordsAreUnknown() {
        let reason = TaskFailureText.reason("[插件]", includesPlugins: true, texts: texts)
        #expect(reason == "appFailUnknown")
    }
}
