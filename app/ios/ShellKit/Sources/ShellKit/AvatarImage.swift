import Foundation
import ImageIO
import UniformTypeIdentifiers

/// 用户选的一张头像：给界面裁剪用的预览，和交给 `agent.profile.setAvatar` 的字节。
///
/// agent 只解 PNG、JPEG、WebP、GIF、BMP，且限制边长。它能收的图片原样上传；其余（多为 HEIC）转成 JPEG。
/// 协议里的裁剪区域是比例，agent 又只留 256 像素，所以转换时可以顺便缩小。
public struct AvatarImage: Sendable {
    /// 预览最长边（CONTRACT `image.pickAvatar`）。
    static let previewEdge = 1024
    /// 转换后的最长边。
    static let convertedEdge = 2048
    /// 协议的 `AVATAR_SOURCE_MAX_BYTES` 与 agent 的 `MAX_SOURCE_DIMENSION`。
    static let maxBytes = 10 * 1024 * 1024
    static let maxEdge = 8192
    /// 只有 JPEG 能边解码边缩小；其他格式可能要先解出整张，按每像素 4 字节算约 400 MB。
    static let maxPixels = 100_000_000
    static let maxJPEGPixels = 400_000_000

    public let previewDataURL: String
    public let upload: Data
    /// 原图摆正后的像素尺寸，不是预览的尺寸。
    public let width: Int
    public let height: Int

    /// 图片损坏、无法识别或过大 → nil；文件读不出则抛错。会阻塞，不要在主线程调用。
    public init?(contentsOf url: URL) throws {
        guard let bytes = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize, bytes <= Self.maxBytes else { return nil }
        let options = [kCGImageSourceShouldCache: false] as CFDictionary
        guard let source = CGImageSourceCreateWithURL(url as CFURL, options),
            let header = Header(source),
            header.pixels <= (header.type == .jpeg ? Self.maxJPEGPixels : Self.maxPixels),
            let image = Self.decode(source, edge: Self.previewEdge),
            Self.isIntact(source)
        else { return nil }

        let opaque = [.none, .noneSkipFirst, .noneSkipLast].contains(image.alphaInfo)
        let type = opaque ? UTType.jpeg : .png
        guard let preview = image.encoded(as: type) else { return nil }
        previewDataURL = preview.dataURL(type)
        (width, height) = header.orientedSize
        if header.isAccepted {
            upload = try Data(contentsOf: url)
        } else {
            guard let converted = Self.decode(source, edge: Self.convertedEdge)?.encoded(as: .jpeg) else { return nil }
            upload = converted
        }
    }

    /// 截断的文件 ImageIO 仍能给出一部分画面，agent 会拒绝。解码之后才判断得出。
    private static func isIntact(_ source: CGImageSource) -> Bool {
        let broken: [CGImageSourceStatus] = [.statusUnexpectedEOF, .statusInvalidData, .statusIncomplete]
        return !broken.contains(CGImageSourceGetStatus(source)) && !broken.contains(CGImageSourceGetStatusAtIndex(source, 0))
    }

    /// 最长边不超过 `edge`，并按方向标记摆正；小图不放大。
    private static func decode(_ source: CGImageSource, edge: Int) -> CGImage? {
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: edge,
        ]
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
    }

    /// 文件头里的信息，不解码像素。
    struct Header {
        var type: UTType
        var width: Int
        var height: Int
        /// EXIF 方向，1 = 已经摆正，5–8 = 宽高对调。
        var orientation = 1

        var pixels: Int {
            let (value, overflow) = width.multipliedReportingOverflow(by: height)
            return overflow ? .max : value
        }

        var orientedSize: (width: Int, height: Int) {
            (5 ... 8).contains(orientation) ? (height, width) : (width, height)
        }

        /// agent 能不能直接收下原文件。
        var isAccepted: Bool {
            // 方向标记只有 JPEG 两边解释一致；其他格式带标记时转成已摆正的。
            let formats: [UTType] = orientation == 1 ? [.jpeg, .png, .webP, .gif, .bmp] : [.jpeg]
            return formats.contains(type) && max(width, height) <= AvatarImage.maxEdge
        }
    }
}

extension AvatarImage.Header {
    init?(_ source: CGImageSource) {
        guard let identifier = CGImageSourceGetType(source) as String?, let type = UTType(identifier),
            let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
            let width = properties[kCGImagePropertyPixelWidth] as? Int, width > 0,
            let height = properties[kCGImagePropertyPixelHeight] as? Int, height > 0
        else { return nil }
        self.init(
            type: type, width: width, height: height, orientation: properties[kCGImagePropertyOrientation] as? Int ?? 1
        )
    }
}

extension CGImage {
    /// 编码失败 → nil。JPEG 质量 0.9，透明处填白。
    func encoded(as type: UTType) -> Data? {
        let data = NSMutableData()
        guard let output = CGImageDestinationCreateWithData(data, type.identifier as CFString, 1, nil) else { return nil }
        let options: [CFString: Any] = [
            kCGImageDestinationLossyCompressionQuality: 0.9,
            kCGImageDestinationBackgroundColor: CGColor(gray: 1, alpha: 1),
        ]
        CGImageDestinationAddImage(output, self, options as CFDictionary)
        return CGImageDestinationFinalize(output) ? data as Data : nil
    }
}

extension Data {
    func dataURL(_ type: UTType) -> String {
        "data:\(type.preferredMIMEType ?? "application/octet-stream");base64,\(base64EncodedString())"
    }
}
