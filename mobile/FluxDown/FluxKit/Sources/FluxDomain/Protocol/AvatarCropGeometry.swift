import Foundation

/// 头像裁剪框（`agent.profile.setAvatar` 的 `crop`）。坐标系 = 按 EXIF 方向摆正后的源图（宽 W、高 H、短边 S）：
/// `x = 裁剪框左边像素 / W`，`y = 上边像素 / H`，`size = 裁剪框边长像素 / S`。
/// 合法范围：`x`、`y` ∈ [0, 1)；`size` ∈ (0, 1]；越界由 agent 以 InvalidParams（`crop`）拒绝。
public struct AvatarCrop: Sendable, Hashable, Codable {
    public var x: Double
    public var y: Double
    public var size: Double

    public init(x: Double, y: Double, size: Double) {
        self.x = x
        self.y = y
        self.size = size
    }
}

/// 裁剪视口的几何（纯计算，无 UI 依赖）：正方形视口里显示摆正后的图片，缩放 1×–4×，任何时刻图片都覆盖整个视口。
///
/// - 缩放 1× = 短边恰好填满视口（cover），初始居中。
/// - 显示比例 `scale = viewport / S × zoom`；图片左上角相对视口的偏移 `(offsetX, offsetY)` ≤ 0。
/// - 缩放以视口中心为锚点，平移 / 缩放 / 改变视口大小后偏移都会夹回。
public struct AvatarCropGeometry: Sendable, Equatable {
    public static let minZoom = 1.0
    public static let maxZoom = 4.0

    public private(set) var viewport: Double
    public let imageWidth: Double
    public let imageHeight: Double
    public private(set) var zoom = AvatarCropGeometry.minZoom
    public private(set) var offsetX = 0.0
    public private(set) var offsetY = 0.0

    /// 视口边长与图片宽高必须是有限正数，否则 nil。
    public init?(viewport: Double, imageWidth: Double, imageHeight: Double) {
        guard Self.isPositive(viewport), Self.isPositive(imageWidth), Self.isPositive(imageHeight) else { return nil }
        self.viewport = viewport
        self.imageWidth = imageWidth
        self.imageHeight = imageHeight
        offsetX = (viewport - displayedWidth) / 2
        offsetY = (viewport - displayedHeight) / 2
    }

    private static func isPositive(_ value: Double) -> Bool { value.isFinite && value > 0 }

    /// 图片短边（像素）。
    public var shortSide: Double { min(imageWidth, imageHeight) }

    /// 显示比例（视口点 / 图片像素）。
    public var scale: Double { viewport / shortSide * zoom }

    public var displayedWidth: Double { imageWidth * scale }
    public var displayedHeight: Double { imageHeight * scale }

    /// 设置偏移（相对视口左上角，夹到图片覆盖整个视口的范围）。非有限值忽略。
    public mutating func setOffset(x: Double, y: Double) {
        guard x.isFinite, y.isFinite else { return }
        offsetX = min(0, max(x, min(0, viewport - displayedWidth)))
        offsetY = min(0, max(y, min(0, viewport - displayedHeight)))
    }

    /// 设置缩放（夹到 1×–4×），以视口中心为锚点：视口中心对应的图片点不动。非有限值忽略。
    public mutating func setZoom(_ newZoom: Double) {
        guard newZoom.isFinite else { return }
        let target = min(Self.maxZoom, max(Self.minZoom, newZoom))
        let center = viewport / 2
        let anchorX = (center - offsetX) / scale
        let anchorY = (center - offsetY) / scale
        zoom = target
        setOffset(x: center - anchorX * scale, y: center - anchorY * scale)
    }

    /// 视口边长变化（旋转 / 分屏）：保持当前裁剪区域不变。非法边长忽略。
    public mutating func resize(viewport newViewport: Double) {
        guard Self.isPositive(newViewport), newViewport != viewport else { return }
        let before = crop
        viewport = newViewport
        let newScale = scale
        setOffset(x: -before.x * imageWidth * newScale, y: -before.y * imageHeight * newScale)
    }

    /// 当前裁剪框（`x`、`y` 夹进 [0, 1 − 框边长 / 边)，`size = 1 / zoom`）。
    public var crop: AvatarCrop {
        let s = scale
        let sidePx = viewport / s
        // `0 - offset`：偏移为 0 时得 +0（不产生 -0.0）。
        let left = (0 - offsetX) / s
        let top = (0 - offsetY) / s
        let maxX = max(0, 1 - sidePx / imageWidth)
        let maxY = max(0, 1 - sidePx / imageHeight)
        return AvatarCrop(
            x: min(maxX, max(0, left / imageWidth)),
            y: min(maxY, max(0, top / imageHeight)),
            size: 1 / zoom
        )
    }
}
