import Foundation

/// 局域网发现的纯逻辑：TXT 记录 → 设备列表，地址拼装。
///
/// iOS 没有组播权限，Rust 的 mDNS 用不了，由外壳以 Bonjour 浏览 `_fluxdown._tcp`。TXT 键与
/// `native/link/src/discovery.rs` 的广播端一致。内容来自局域网里任意一台机器，一律先清洗。
public enum LanDiscovery {
    public static let serviceType = "_fluxdown._tcp"
    /// 只用来判断本地网络权限：外壳自己广播、自己浏览，找得到就是已允许。不用正式的类型，免得别的设备看见它。
    public static let probeServiceType = "_fluxdown-probe._tcp"
    /// 同时处理的服务上限：每条都要建一次连接来取地址，不能由局域网里的机器决定数量。
    public static let maxServices = 64
    static let maxNameLength = 64

    /// 一条已清洗的服务广告。
    public struct Advert: Equatable, Sendable {
        /// Bonjour 服务实例名；同一台机器有多块网卡时会出现多条同名广告。
        public var service: String
        public var fingerprint: String?
        public var name: String

        public init(service: String, txt: [String: String]) {
            self.service = service
            fingerprint = txt["fp"].flatMap { LanDiscovery.isFingerprint($0) ? $0 : nil }
            let fallback = fingerprint.map { String($0.prefix(12)) } ?? LanDiscovery.sanitize(service) ?? ""
            name = LanDiscovery.sanitize(txt["name"]) ?? fallback
        }

        /// 去重依据：指纹，没有指纹时用实例名。
        public var id: String { fingerprint ?? service }
    }

    /// 同一台机器只留一条，按名称排序。浏览结果是无序集合，先按实例名排序，保证每次留下同一条。
    public static func devices(_ adverts: [Advert]) -> [Advert] {
        var seen = Set<String>()
        return adverts.sorted { $0.service < $1.service }.filter { seen.insert($0.id).inserted }.sorted {
            let order = $0.name.localizedCaseInsensitiveCompare($1.name)
            return order == .orderedSame ? $0.id < $1.id : order == .orderedAscending
        }
    }

    /// `lan.found` 的载荷。
    public static func json(_ devices: [(advert: Advert, address: String)], error: String?) -> JSONValue {
        [
            "devices": .array(devices.map { device in
                [
                    "name": .string(device.advert.name), "address": .string(device.address),
                    "fingerprint": JSONValue(optional: device.advert.fingerprint),
                ]
            }),
            "error": JSONValue(optional: error),
        ]
    }

    /// 64 位小写十六进制。
    static func isFingerprint(_ text: String) -> Bool {
        text.utf8.count == 64 && text.utf8.allSatisfy { (0x30 ... 0x39).contains($0) || (0x61 ... 0x66).contains($0) }
    }

    /// 去掉控制字符与双向控制字符，去首尾空白并截断；结果为空 → nil。
    static func sanitize(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let visible = String(String.UnicodeScalarView(raw.unicodeScalars.filter { !isUnsafe($0) }))
        let text = visible.trimmingCharacters(in: .whitespacesAndNewlines).prefix(maxNameLength)
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    private static func isUnsafe(_ scalar: Unicode.Scalar) -> Bool {
        if scalar.properties.generalCategory == .control { return true }
        return switch scalar.value {
        case 0x061C, 0x200E, 0x200F, 0x202A ... 0x202E, 0x2066 ... 0x2069: true
        default: false
        }
    }

    /// IPv4 地址字节 → `a.b.c.d:port`；长度不对 → nil。
    public static func address(ipv4 bytes: [UInt8], port: UInt16) -> String? {
        bytes.count == 4 ? bytes.map(String.init).joined(separator: ".") + ":\(port)" : nil
    }
}
