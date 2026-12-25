import CoreGraphics
import CoreImage
import CoreImage.CIFilterBuiltins
import Foundation

/// 二维码图片。只在本地编码，不解析也不请求其中的地址。
public enum QRImage {
    /// 纠错级别 M 最多容纳的字节数（版本 40）。
    static let maxBytes = 2331
    /// 四周留白的模块数，规范要求至少 4。
    static let quietZone = 4
    /// 图片边长的下限：每个模块占整数个像素，放大显示时边缘仍清楚。
    static let minEdge = 720

    /// `png` 的 data URL 形式。
    public static func dataURL(_ text: String) -> String? { png(text)?.dataURL(.png) }

    /// 分享出去的文件名。`name` 来自界面，可能含用户起的设备名：去掉路径分隔、各系统文件名不允许的字符
    /// 与首尾的点，什么都不剩时用 `qr`。
    public static func fileName(_ name: String) -> String {
        let allowed = String(String.UnicodeScalarView(name.unicodeScalars.filter { !#"/\:*?"<>|"#.unicodeScalars.contains($0) }))
        var base = LanDiscovery.sanitize(allowed) ?? ""
        // 一个字符可以由很多字节组成，文件系统按字节限制长度。
        while base.utf8.count > maxNameBytes { base.removeLast() }
        base = base.trimmingCharacters(in: CharacterSet(charactersIn: ".").union(.whitespacesAndNewlines))
        return (base.isEmpty ? "qr" : base) + ".png"
    }

    private static let maxNameBytes = 200

    /// 白底黑码的 PNG；空文本或超出容量 → nil。固定黑白两色，深色外观下也能扫。
    public static func png(_ text: String) -> Data? {
        let bytes = Data(text.utf8)
        guard !bytes.isEmpty, bytes.count <= maxBytes, let code = modules(bytes) else { return nil }
        let count = code.count + 2 * quietZone
        let scale = max(4, (minEdge + count - 1) / count)
        guard let canvas = gray(width: count * scale, height: count * scale) else { return nil }
        canvas.setFillColor(gray: 1, alpha: 1)
        canvas.fill(CGRect(x: 0, y: 0, width: canvas.width, height: canvas.height))
        canvas.setFillColor(gray: 0, alpha: 1)
        for (row, line) in code.enumerated() {
            // 画布原点在左下角，矩阵第一行在最上面。
            let y = (count - 1 - quietZone - row) * scale
            for (column, isDark) in line.enumerated() where isDark {
                canvas.fill(CGRect(x: (quietZone + column) * scale, y: y, width: scale, height: scale))
            }
        }
        return canvas.makeImage()?.encoded(as: .png)
    }

    /// 模块矩阵，从上到下、从左到右，`true` = 深色，不含留白。
    private static func modules(_ bytes: Data) -> [[Bool]]? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = bytes
        filter.correctionLevel = "M"
        // 软件渲染：图只有一百多像素，也不受后台不能用 GPU 的限制。
        guard let output = filter.outputImage,
            let image = CIContext(options: [.useSoftwareRenderer: true]).createCGImage(output, from: output.extent),
            let canvas = gray(width: image.width, height: image.height)
        else { return nil }
        canvas.interpolationQuality = .none
        canvas.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
        guard let pixels = canvas.data?.assumingMemoryBound(to: UInt8.self) else { return nil }
        let isDark = { (row: Int, column: Int) in pixels[row * canvas.bytesPerRow + column] < 128 }

        // 系统生成的图自带一圈留白，宽度没有写进文档。左上角的定位图案一定贴边，由它找出真正的起点。
        let side = min(image.width, image.height)
        guard let margin = (0 ..< side).first(where: { isDark($0, $0) }), side > 2 * margin else { return nil }
        let range = margin ..< side - margin
        return range.map { row in range.map { column in isDark(row, column) } }
    }

    private static func gray(width: Int, height: Int) -> CGContext? {
        CGContext(
            data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue
        )
    }
}
