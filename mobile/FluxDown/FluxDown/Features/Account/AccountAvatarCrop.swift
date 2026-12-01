import FluxDomain
import SwiftUI
import UIKit

// 头像手动裁剪：正方形视口 + 圆形遮罩，拖动平移、捏合 / 滑块缩放（1×–4×）。
// 偏移夹取与 crop 换算是 `AvatarCropGeometry`（FluxDomain，可单测）；这里只管手势与绘制。

/// 待裁剪的头像：已归一化（摆正、缩放、JPEG / PNG）的上传字节及其解码图。
/// 宽高取自实际上传字节解码后的像素尺寸（`AvatarImagePreparer` 已把 EXIF 方向烘进像素，无方向标记），
/// 与 agent 解码后的坐标系一致。
struct AvatarCropRequest: Identifiable {
    let id = UUID()
    let data: Data
    let image: UIImage
    let geometry: AvatarCropGeometry

    /// 字节无法解码为有尺寸的图片时 nil。
    init?(data: Data) {
        guard let image = UIImage(data: data),
              let geometry = AvatarCropGeometry(
                  viewport: AvatarCropSheet.defaultViewport,
                  imageWidth: image.size.width * image.scale,
                  imageHeight: image.size.height * image.scale
              )
        else { return nil }
        self.data = data
        self.image = image
        self.geometry = geometry
    }
}

/// 圆形遮罩：矩形减去内切圆（偶奇填充），圆外压暗。
private nonisolated struct CircleCutout: Shape {
    func path(in rect: CGRect) -> Path {
        var path = Path()
        path.addRect(rect)
        path.addEllipse(in: rect)
        return path
    }
}

struct AvatarCropSheet: View {
    /// 视口默认边长；实际按可用空间在 160–320 内自适应。
    nonisolated static let defaultViewport = 280.0
    private nonisolated static let minViewport = 160.0
    private nonisolated static let maxViewport = 320.0
    /// 视口之外的固定占用：提示、滑块、间距、导航栏。
    private nonisolated static let chromeHeight = 220.0
    private nonisolated static let horizontalMargin = 24.0

    @Environment(\.dismiss) private var dismiss
    let request: AvatarCropRequest
    /// 确认：交回裁剪框；关闭由本 sheet 负责。
    let onConfirm: (AvatarCrop) -> Void

    @State private var geometry: AvatarCropGeometry
    @State private var dragBase: CGPoint?
    @State private var pinchBase: Double?

    init(request: AvatarCropRequest, onConfirm: @escaping (AvatarCrop) -> Void) {
        self.request = request
        self.onConfirm = onConfirm
        _geometry = State(initialValue: request.geometry)
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 20) {
                Text(L("accountAvatarCropHint"))
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
                cropArea
                zoomControl
            }
            .padding(.horizontal, Self.horizontalMargin)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            .padding(.top, 12)
            .onGeometryChange(for: Double.self) { proxy in
                let fitting = min(Double(proxy.size.width) - Self.horizontalMargin * 2, Double(proxy.size.height) - Self.chromeHeight)
                return min(max(fitting, Self.minViewport), Self.maxViewport)
            } action: { side in
                geometry.resize(viewport: side)
            }
            .navigationTitle(L("accountAvatarCropTitle"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L("cancel")) { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L("accountAvatarCropConfirm")) {
                        onConfirm(geometry.crop)
                        dismiss()
                    }
                }
            }
        }
        // 视口内的拖动不应带走整个 sheet；取消走按钮。
        .interactiveDismissDisabled()
    }

    // MARK: 视口

    private var cropArea: some View {
        let side = geometry.viewport
        return Image(uiImage: request.image)
            .resizable()
            .frame(width: geometry.displayedWidth, height: geometry.displayedHeight)
            .offset(x: geometry.offsetX, y: geometry.offsetY)
            .frame(width: side, height: side, alignment: .topLeading)
            .clipShape(.rect(cornerRadius: 16))
            .overlay {
                CircleCutout()
                    .fill(Color.black.opacity(0.55), style: FillStyle(eoFill: true))
                    .clipShape(.rect(cornerRadius: 16))
                    .overlay { Circle().strokeBorder(.white.opacity(0.85), lineWidth: 1.5) }
                    .allowsHitTesting(false)
            }
            .contentShape(.rect)
            .gesture(dragGesture)
            .simultaneousGesture(pinchGesture)
            .accessibilityElement()
            .accessibilityLabel(L("accountAvatarCropTitle"))
            .accessibilityHint(L("accountAvatarCropHint"))
            .accessibilityAdjustableAction { direction in
                switch direction {
                case .increment: geometry.setZoom(geometry.zoom + 0.5)
                case .decrement: geometry.setZoom(geometry.zoom - 0.5)
                @unknown default: break
                }
            }
    }

    private var dragGesture: some Gesture {
        DragGesture()
            .onChanged { value in
                let base = dragBase ?? CGPoint(x: geometry.offsetX, y: geometry.offsetY)
                dragBase = base
                geometry.setOffset(x: base.x + value.translation.width, y: base.y + value.translation.height)
            }
            .onEnded { _ in dragBase = nil }
    }

    private var pinchGesture: some Gesture {
        MagnifyGesture()
            .onChanged { value in
                let base = pinchBase ?? geometry.zoom
                pinchBase = base
                geometry.setZoom(base * value.magnification)
            }
            .onEnded { _ in pinchBase = nil }
    }

    // MARK: 缩放

    private var zoomControl: some View {
        HStack(spacing: 12) {
            Image(systemName: "minus.magnifyingglass").foregroundStyle(.secondary)
            Slider(
                value: Binding(get: { geometry.zoom }, set: { geometry.setZoom($0) }),
                in: AvatarCropGeometry.minZoom...AvatarCropGeometry.maxZoom
            )
            .accessibilityLabel(L("accountAvatarCropZoom"))
            .accessibilityValue(zoomText)
            Image(systemName: "plus.magnifyingglass").foregroundStyle(.secondary)
        }
        .frame(maxWidth: 360)
    }

    private var zoomText: String {
        "\(geometry.zoom.formatted(.number.precision(.fractionLength(1))))×"
    }
}
