import CoreGraphics
import Foundation
import ImageIO
import Testing
import UniformTypeIdentifiers

@testable import ShellKit

struct AvatarImageTests {
    @Test func largeJPEGIsShrunkForPreviewButUploadedAsIs() throws {
        let file = try TemporaryImage(width: 3000, height: 2000, type: .jpeg)
        let image = try #require(try AvatarImage(contentsOf: file.url))
        #expect(image.width == 3000 && image.height == 2000)
        #expect(image.upload == file.data)
        let preview = try decoded(image.previewDataURL)
        #expect(max(preview.width, preview.height) == 1024)
        #expect(image.previewDataURL.hasPrefix("data:image/jpeg;base64,"))
    }

    @Test func orientationMarkerIsApplied() throws {
        let file = try TemporaryImage(width: 400, height: 200, type: .jpeg, orientation: 6)
        let image = try #require(try AvatarImage(contentsOf: file.url))
        #expect(image.width == 200 && image.height == 400)
        let preview = try decoded(image.previewDataURL)
        #expect(preview.width == 200 && preview.height == 400)
    }

    /// agent 不认识 HEIC，上传的必须是它能解的格式；报告的仍是原图尺寸。
    @Test func heicIsUploadedAsJPEG() throws {
        let file = try TemporaryImage(width: 3000, height: 1500, type: .heic)
        let image = try #require(try AvatarImage(contentsOf: file.url))
        let source = try #require(CGImageSourceCreateWithData(image.upload as CFData, nil))
        #expect(CGImageSourceGetType(source) as String? == UTType.jpeg.identifier)
        let upload = try #require(CGImageSourceCreateImageAtIndex(source, 0, nil))
        #expect(upload.width == 2048 && upload.height == 1024)
        #expect(image.width == 3000 && image.height == 1500)
    }

    @Test func transparencySurvives() throws {
        let file = try TemporaryImage(width: 64, height: 64, type: .png, isTransparent: true)
        let image = try #require(try AvatarImage(contentsOf: file.url))
        #expect(image.previewDataURL.hasPrefix("data:image/png;base64,"))
        // 小图不放大。
        #expect(try decoded(image.previewDataURL).width == 64)
    }

    @Test func damagedFilesAreRejectedWithoutCrashing() throws {
        let file = try TemporaryImage(width: 300, height: 300, type: .png)
        for data in [Data(), Data("not an image".utf8), file.data.prefix(20)] {
            try data.write(to: file.url)
            #expect(try AvatarImage(contentsOf: file.url) == nil)
        }
    }

    @Test func filesOverTheLimitAreRejected() throws {
        let file = try TemporaryImage(width: 64, height: 64, type: .jpeg)
        // 图片数据之后的多余字节不影响解码，只有大小超限。
        try (file.data + Data(count: 10 * 1024 * 1024)).write(to: file.url)
        #expect(try AvatarImage(contentsOf: file.url) == nil)
    }

    @Test(arguments: [
        (UTType.jpeg, 1, 4000, true),
        (.jpeg, 6, 4000, true),
        (.webP, 1, 8192, true),
        (.png, 6, 4000, false),
        (.heic, 1, 4000, false),
        (.png, 1, 8193, false),
    ])
    func uploadsOnlyWhatTheAgentAccepts(type: UTType, orientation: Int, width: Int, accepted: Bool) {
        let header = AvatarImage.Header(type: type, width: width, height: 100, orientation: orientation)
        #expect(header.isAccepted == accepted)
    }

    private func decoded(_ dataURL: String) throws -> CGImage {
        let base64 = try #require(dataURL.split(separator: ",").last)
        let data = try #require(Data(base64Encoded: String(base64)))
        let source = try #require(CGImageSourceCreateWithData(data as CFData, nil))
        return try #require(CGImageSourceCreateImageAtIndex(source, 0, nil))
    }
}

/// 临时目录里的一张测试图，用完即删。
private final class TemporaryImage {
    let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    let data: Data

    init(width: Int, height: Int, type: UTType, orientation: Int = 1, isTransparent: Bool = false) throws {
        let alpha: CGImageAlphaInfo = isTransparent ? .premultipliedLast : .noneSkipLast
        let context = try #require(
            CGContext(
                data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: alpha.rawValue
            ))
        context.setFillColor(red: 1, green: 0, blue: 0, alpha: 1)
        context.fill(CGRect(x: 0, y: 0, width: width / 2, height: height))
        let output = NSMutableData()
        let destination = try #require(CGImageDestinationCreateWithData(output, type.identifier as CFString, 1, nil))
        let image = try #require(context.makeImage())
        CGImageDestinationAddImage(destination, image, [kCGImagePropertyOrientation: orientation] as CFDictionary)
        try #require(CGImageDestinationFinalize(destination))
        data = output as Data
        try data.write(to: url)
    }

    deinit { try? FileManager.default.removeItem(at: url) }
}
