import Foundation
import Testing

@testable import ShellKit

struct SystemRulesTests {
    @Test(arguments: ["https://fluxdown.app/a?b=c", " HTTP://192.168.1.2:80 ", "mailto:help@example.com"])
    func webAndMailLinksOpen(text: String) {
        #expect(ExternalLink.url(text) != nil)
    }

    @Test(arguments: ["", "fluxdown.app", "https://", "javascript:alert(1)", "file:///etc/passwd", "tel:10086", "fluxdown://x"])
    func otherLinksDoNot(text: String) {
        #expect(ExternalLink.url(text) == nil)
    }

    @Test func claimHoldsOnlyWhileItsInterfaceIsVisible() {
        var claims = InterfaceClaims<Int>()
        claims.set(1, true)
        #expect(claims.isActive(visible: [1, 2]))
        #expect(!claims.isActive(visible: [2]))
        #expect(!claims.isActive(visible: []))
        // 重新看见后不必再次提出。
        #expect(claims.isActive(visible: [1]))
        claims.set(2, true)
        claims.set(1, false)
        #expect(!claims.isActive(visible: [1]))
        #expect(claims.isActive(visible: [2]))
    }

    @Test(arguments: [
        ("http://nas:8080/a", "http://nas:8080/b", true),
        ("http://nas/a", "https://NAS/a", true),
        ("https://nas/a", "http://nas/a", false),
        ("http://nas:8080/a", "http://nas:9090/a", false),
        ("https://nas/a", "https://example.com/a", false),
    ])
    func accessKeyFollowsOnlySafeRedirects(from: String, to: String, allowed: Bool) throws {
        let old = try #require(URL(string: from))
        let new = try #require(URL(string: to))
        #expect(LogExportEndpoint.allowsRedirect(from: old, to: new) == allowed)
    }

    @Test(arguments: [
        ("nas:17800", "http://nas:17800/api/web/logs/export"),
        ("wss://example.com/flux/rpc?x=1#y", "https://example.com/flux/api/web/logs/export"),
        ("ws://10.0.0.2/", "http://10.0.0.2/api/web/logs/export"),
    ])
    func logExportAddressKeepsProxyPath(endpoint: String, expected: String) {
        #expect(LogExportEndpoint.url(for: endpoint)?.absoluteString == expected)
    }

    @Test func logExportAddressRejectsOtherSchemes() {
        #expect(LogExportEndpoint.url(for: "ftp://nas") == nil)
        #expect(LogExportEndpoint.url(for: "  ") == nil)
    }
}

struct DiagnosticReportTests {
    @Test(arguments: [
        "open https://nas/file.zip?token=hunter2 failed",
        "cookie: a=hunter2; b=hunter2",
        "Authorization: Basic hunter2",
        "sent Bearer hunter2",
        #"{"accessKey":"hunter2"}"#,
        "proxy_password = hunter2",
        "magnet:?xt=urn:btih:hunter2",
        "ed2k://|file|my hunter2.iso|10|0123456789abcdef0123456789abcdef|/",
    ])
    func secretsAreRemoved(line: String) {
        #expect(!DiagnosticReport.text(facts: [], log: [line]).contains("hunter2"))
    }

    @Test func factsKeepTheirOrderAndStayOnOneLine() {
        let text = DiagnosticReport.text(facts: [("os", "27.2"), ("app", "a\nb")], log: [])
        #expect(text == "os: 27.2\napp: a b\n\n== shell log ==\n(empty)\n")
    }
}

struct LanDiscoveryTests {
    private let fingerprint = String(repeating: "ab", count: 32)

    @Test func oneMachineIsListedOnce() {
        let adverts = [
            LanDiscovery.Advert(service: "nas (2)", txt: ["fp": fingerprint, "name": "书房"]),
            LanDiscovery.Advert(service: "nas", txt: ["fp": fingerprint, "name": "书房"]),
            LanDiscovery.Advert(service: "desk", txt: ["name": "Desk"]),
        ]
        let services = LanDiscovery.devices(adverts).map(\.service)
        #expect(Set(services) == ["nas", "desk"] && services.count == 2)
    }

    @Test func untrustedTextIsCleaned() {
        let advert = LanDiscovery.Advert(service: "nas", txt: ["fp": "XYZ", "name": "a\u{202E}b\u{0007}\n"])
        #expect(advert.name == "ab")
        #expect(advert.fingerprint == nil)
        let long = LanDiscovery.Advert(service: "nas", txt: ["name": String(repeating: "x", count: 500)])
        #expect(long.name.count == 64)
    }

    @Test func addressNeedsFourBytes() {
        #expect(LanDiscovery.address(ipv4: [192, 168, 1, 20], port: 17800) == "192.168.1.20:17800")
        #expect(LanDiscovery.address(ipv4: [1, 2], port: 1) == nil)
    }
}
