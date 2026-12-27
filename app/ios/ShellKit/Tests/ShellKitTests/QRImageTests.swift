import CoreImage
import Foundation
import Testing

@testable import ShellKit

struct QRImageTests {
    @Test(arguments: ["fluxdown://pair?code=123456", "配对码：８８８", String(repeating: "a", count: 600)])
    func encodedTextScansBack(text: String) throws {
        let png = try #require(QRImage.png(text))
        let image = try #require(CIImage(data: png))
        let detector = try #require(
            CIDetector(ofType: CIDetectorTypeQRCode, context: nil, options: [CIDetectorAccuracy: CIDetectorAccuracyHigh]))
        let messages = detector.features(in: image).compactMap { ($0 as? CIQRCodeFeature)?.messageString }
        #expect(messages == [text])
    }

    /// 版本 1 是 21 个模块，两侧各留 4 个，共 29 个。
    @Test func quietZoneSurroundsTheCode() throws {
        let png = try #require(QRImage.png("a"))
        let image = try #require(CIImage(data: png))
        let edge = Int(image.extent.width)
        #expect(edge >= 720 && edge.isMultiple(of: 29))
        let module = edge / 29
        #expect(try gray(image, x: module * 4 - 1, y: edge / 2) == 255)
        #expect(try gray(image, x: module * 4, y: edge - module * 4 - 1) == 0)
    }

    @Test func emptyOrOversizedTextIsRejected() {
        #expect(QRImage.png("") == nil)
        #expect(QRImage.png(String(repeating: "a", count: 2331)) != nil)
        #expect(QRImage.png(String(repeating: "a", count: 2332)) == nil)
    }

    @Test(arguments: [
        ("FluxDown 配对码", "FluxDown 配对码.png"),
        ("../../a/b", "ab.png"),
        (#"a:b*c?"<>|\d"#, "abcd.png"),
        ("a\n\u{202E}b\u{0}", "ab.png"),
        (" .hidden. ", "hidden.png"),
        ("", "qr.png"), (" /../ ", "qr.png"),
    ])
    func fileNameIsSafe(name: String, expected: String) {
        #expect(QRImage.fileName(name) == expected)
    }

    @Test func longFileNameFitsTheFileSystem() {
        let name = QRImage.fileName(String(repeating: "👨‍👩‍👧‍👦", count: 100))
        #expect(name.hasPrefix("👨‍👩‍👧‍👦") && name.hasSuffix(".png"))
        #expect(name.utf8.count <= 255)
    }

    private func gray(_ image: CIImage, x: Int, y: Int) throws -> UInt8 {
        var pixel: [UInt8] = [0, 0, 0, 0]
        CIContext(options: [.useSoftwareRenderer: true]).render(
            image, toBitmap: &pixel, rowBytes: 4, bounds: CGRect(x: x, y: y, width: 1, height: 1), format: .RGBA8,
            colorSpace: CGColorSpace(name: CGColorSpace.sRGB)
        )
        return pixel[0]
    }
}
