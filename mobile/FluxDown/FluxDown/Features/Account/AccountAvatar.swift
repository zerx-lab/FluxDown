import FluxDomain
import Foundation
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

// 账户头像：显示（圆形 cover，加载中 / 失败回退首字母）与上传前的图片归一化。
// 头像地址 / 大小上限 / 错误归类的纯规则在 `AccountRules`（FluxDomain）。

/// 圆形账户头像：有 `avatarUrl` 用 `AsyncImage`（`.scaledToFill()` + 圆形裁切）；加载中 / 失败 / 无头像回退首字母（不出现裂图）。
struct AccountAvatarView: View {
    let user: CloudUser
    let side: CGFloat

    var body: some View {
        Group {
            if let url = AccountRules.avatarURL(user) {
                AsyncImage(url: url) { phase in
                    if let image = phase.image {
                        image.resizable().scaledToFill()
                    } else {
                        initial
                    }
                }
            } else {
                initial
            }
        }
        .frame(width: side, height: side)
        .clipShape(.circle)
        .accessibilityHidden(true)
    }

    private var initial: some View {
        Text(AccountRules.avatarInitial(user) ?? "")
            .font(.system(size: side * 0.42, weight: .semibold, design: .rounded))
            .foregroundStyle(.tint)
            .frame(width: side, height: side)
            .background(Color.accentColor.opacity(0.12), in: .circle)
            .overlay {
                if AccountRules.avatarInitial(user) == nil {
                    Image(systemName: "person.fill").font(.system(size: side * 0.4)).foregroundStyle(.tint)
                }
            }
    }
}

/// 上传前把相册图片归一化：agent 不支持 HEIC，且相机原图体积大。
/// 用 ImageIO 缩略图解码（只解到目标尺寸、顺带应用 EXIF 方向，输出不带方向标记），长边 ≤ ``maxEdge``；
/// 不透明图编码为 JPEG(0.9)，带透明通道的编码为 PNG（避免透明处变黑）。
/// 结果既是上传字节，也是裁剪 sheet 显示的图片：`AvatarCrop` 的坐标系就是它的像素尺寸。
nonisolated enum AvatarImagePreparer {
    static let maxEdge = 1024
    static let jpegQuality = 0.9

    /// 无法解码 / 编码返回 nil（调用方按 `accountAvatarInvalid` 提示）。
    static func prepare(_ source: Data) -> Data? {
        guard let imageSource = CGImageSourceCreateWithData(source as CFData, nil) else { return nil }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: maxEdge,
        ]
        guard let image = CGImageSourceCreateThumbnailAtIndex(imageSource, 0, options as CFDictionary) else { return nil }
        let opaque: Bool = switch image.alphaInfo {
        case .none, .noneSkipFirst, .noneSkipLast: true
        default: false
        }
        let output = NSMutableData()
        let type = opaque ? UTType.jpeg : UTType.png
        guard let destination = CGImageDestinationCreateWithData(output, type.identifier as CFString, 1, nil) else { return nil }
        let properties: [CFString: Any] = opaque ? [kCGImageDestinationLossyCompressionQuality: jpegQuality] : [:]
        CGImageDestinationAddImage(destination, image, properties as CFDictionary)
        guard CGImageDestinationFinalize(destination) else { return nil }
        return output as Data
    }
}
