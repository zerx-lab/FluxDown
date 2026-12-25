import Foundation

/// 外壳文案里的大小、速度与剩余时间。规则与 TSX 的 `fmt`、Android 外壳一致。
public struct ShellFormat: Equatable, Sendable {
    /// `appearance.file_size_units`：只改单位写法，换算都是 1024 进制。
    public enum SizeUnits: String, Sendable { case legacy, iec }
    /// `mobile.speed_unit`：`bits` 按 1000 进制的比特率显示。
    public enum SpeedUnit: String, Sendable { case bytes, bits }

    public var sizeUnits: SizeUnits
    public var speedUnit: SpeedUnit

    public init(sizeUnits: SizeUnits = .legacy, speedUnit: SpeedUnit = .bytes) {
        self.sizeUnits = sizeUnits
        self.speedUnit = speedUnit
    }

    private static let legacyLabels = ["B", "KB", "MB", "GB", "TB"]
    private static let iecLabels = ["B", "KiB", "MiB", "GiB", "TiB"]
    private static let bitLabels = ["bps", "Kbps", "Mbps", "Gbps", "Tbps"]

    public func bytes(_ count: Int64) -> String {
        Self.scaled(count, base: 1024, labels: sizeUnits == .iec ? Self.iecLabels : Self.legacyLabels)
    }

    public func speed(_ bytesPerSecond: Int64) -> String {
        switch speedUnit {
        case .bytes: return bytes(bytesPerSecond) + "/s"
        case .bits:
            let (bits, overflow) = bytesPerSecond.multipliedReportingOverflow(by: 8)
            return Self.scaled(overflow ? .max : bits, base: 1000, labels: Self.bitLabels)
        }
    }

    /// ≥100 不留小数、≥10 留 1 位、否则 2 位；最小单位不带小数。
    private static func scaled(_ count: Int64, base: Double, labels: [String]) -> String {
        guard count > 0 else { return "0 \(labels[0])" }
        var value = Double(count)
        var power = 0
        while value >= base, power < labels.count - 1 {
            value /= base
            power += 1
        }
        guard power > 0 else { return "\(count) \(labels[0])" }
        let digits = value >= 100 ? 0 : value >= 10 ? 1 : 2
        return String(format: "%.\(digits)f", locale: Locale(identifier: "en_US_POSIX"), value) + " \(labels[power])"
    }

    /// 剩余秒数：速度或总大小未知、已完成、超过 24 小时都没有可信的值，返回 nil。
    public static func etaSeconds(remaining: Int64, speed: Int64) -> Int64? {
        guard remaining > 0, speed > 0 else { return nil }
        let seconds = (Double(remaining) / Double(speed)).rounded(.up)
        return seconds <= 86_400 ? max(1, Int64(seconds)) : nil
    }

    /// 1 分钟以内写秒，1 小时以内写分钟（向上取整），再长写「小时 分钟」。
    public static func eta(_ seconds: Int64, texts: ShellTexts) -> String {
        if seconds < 60 { return texts(.etaSeconds, ["n": "\(seconds)"]) }
        let minutes = (seconds + 59) / 60
        if minutes < 60 { return texts(.etaMinutes, ["n": "\(minutes)"]) }
        let hours = texts(.etaHours, ["n": "\(minutes / 60)"])
        return minutes % 60 == 0 ? hours : hours + " " + texts(.etaMinutes, ["n": "\(minutes % 60)"])
    }
}
