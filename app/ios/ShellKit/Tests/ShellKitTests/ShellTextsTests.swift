import Foundation
import Testing

@testable import ShellKit

struct ShellTextsTests {
    private static let shipped: Set<String> = ["de", "en", "es", "pt-BR", "zh", "zh-TW"]

    @Test(arguments: [
        (["zh-Hans-CN"], "zh"), (["zh-Hant-HK"], "zh-TW"), (["zh-HK"], "zh-TW"), (["zh-Hans-TW"], "zh"), (["zh"], "zh"),
        (["pt-PT"], "pt-BR"), (["pt_BR"], "pt-BR"), (["en-GB"], "en"), (["de-AT", "en-US"], "de"),
        // 没有打包的语言看下一个首选语言，而不是直接退到英文。
        (["bo-CN", "zh-Hans-CN"], "zh"), (["ug"], "en"), ([], "en"),
    ])
    func picksTheClosestShippedLanguage(preferred: [String], expected: String) {
        #expect(ShellTexts.resolve(preferred, available: Self.shipped) == expected)
    }

    @Test func theChosenLanguageWinsOverTheSystem() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        try write(["mobileRetry": "Retry", "etaSeconds": "{n} sec"], "en", to: directory)
        try write(["mobileRetry": "重试", "etaSeconds": ""], "zh", to: directory)

        let texts = try ShellTexts(directory: directory, selected: "zh", preferred: ["en-US"])
        #expect(texts.language == "zh")
        #expect(texts(.mobileRetry) == "重试")
        // 空译文用英文，两边都没有时露出键名。
        #expect(texts(.etaSeconds, ["n": "5"]) == "5 sec")
        #expect(texts(.etaHours) == "etaHours")
        #expect(try ShellTexts(directory: directory, selected: nil, preferred: ["en-US"])(.mobileRetry) == "Retry")
    }

    private func write(_ table: [String: String], _ language: String, to directory: URL) throws {
        try JSONEncoder().encode(table).write(to: directory.appendingPathComponent("\(language).json"))
    }
}

struct ShellFormatTests {
    private let texts = ShellTexts(
        language: "en", table: ["etaSeconds": "{n} s", "etaMinutes": "{n} min", "etaHours": "{n} h"]
    )

    @Test(arguments: [
        (0, "0 B"), (1023, "1023 B"), (1024, "1.00 KB"), (10_240, "10.0 KB"), (104_857_600, "100 MB"),
        (Int64.max, "8388608 TB"),
    ] as [(Int64, String)])
    func sizesKeepThreeSignificantDigits(count: Int64, expected: String) {
        #expect(ShellFormat().bytes(count) == expected)
    }

    @Test func unitsFollowThePreferences() {
        #expect(ShellFormat(sizeUnits: .iec).speed(1_572_864) == "1.50 MiB/s")
        #expect(ShellFormat(speedUnit: .bits).speed(12_500_000) == "100 Mbps")
        // 极端速度乘 8 会溢出。
        #expect(ShellFormat(speedUnit: .bits).speed(.max).hasSuffix("Tbps"))
    }

    @Test func remainingTimeNeedsATrustworthySpeed() {
        #expect(ShellFormat.etaSeconds(remaining: 1000, speed: 0) == nil)
        #expect(ShellFormat.etaSeconds(remaining: 0, speed: 10) == nil)
        #expect(ShellFormat.etaSeconds(remaining: 1, speed: 1000) == 1)
        #expect(ShellFormat.etaSeconds(remaining: 86_400, speed: 1) == 86_400)
        #expect(ShellFormat.etaSeconds(remaining: 86_401, speed: 1) == nil)
        #expect(ShellFormat.etaSeconds(remaining: .max, speed: 1) == nil)
    }

    @Test(arguments: [
        (59, "59 s"), (60, "1 min"), (61, "2 min"), (3540, "59 min"), (3541, "1 h"), (3600, "1 h"), (5400, "1 h 30 min"),
        (86_400, "24 h"),
    ] as [(Int64, String)])
    func remainingTimeRoundsUp(seconds: Int64, expected: String) {
        #expect(ShellFormat.eta(seconds, texts: texts) == expected)
    }
}
