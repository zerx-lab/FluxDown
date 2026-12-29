import Foundation
import Testing

@testable import ShellKit

private let peerPrefixes = ["magnet:?", "ed2k://"]

private func request(_ url: String, id: String = "id", extraPrefixes: [String] = peerPrefixes) throws -> CaptureRequest {
    let url = try #require(URL(string: url))
    return try #require(CaptureRequest.parse(url, extraPrefixes: extraPrefixes, id: id))
}

/// `fluxdown://download` 唤起，字段值会被编码。
private func envelope(_ fields: KeyValuePairs<String, String>) -> String {
    var allowed = CharacterSet.alphanumerics
    allowed.insert(charactersIn: "-._~")
    let query = fields.map { "\($0.key)=\($0.value.addingPercentEncoding(withAllowedCharacters: allowed) ?? "")" }
    return "fluxdown://download?" + query.joined(separator: "&")
}

@Suite struct CaptureParsingTests {
    @Test func envelopeKeepsNameAndContext() throws {
        let json = try request(envelope([
            "url": "https://h.test/a?x=1&y=2", "filename": "a b.zip", "cookies": "sid=1", "referrer": "https://h.test/",
            "headers": #"{"user-agent":"UA","X-T":"1"}"#,
        ])).json
        #expect(json["links"] == [["url": "https://h.test/a?x=1&y=2", "fileName": "a b.zip", "size": nil]])
        #expect(json["cookies"] == "sid=1")
        #expect(json["referer"] == "https://h.test/")
        #expect(json["userAgent"] == "UA")
        #expect(json["headers"] == ["X-T": "1"])
        #expect(json["failure"] == .null)
    }

    @Test func plusIsASpaceInFormEncoding() throws {
        let parsed = try request("fluxdown://download?url=https%3A%2F%2Fh.test%2Fa&filename=a+b%2Bc.zip")
        #expect(parsed.links.first?.fileName == "a b+c.zip")
    }

    @Test func aLineSeparatedListIsKeptWhole() throws {
        let parsed = try request(envelope(["url": "https://h.test/a\n\n https://h.test/b "]))
        #expect(parsed.links == [CaptureLink("https://h.test/a"), CaptureLink("https://h.test/b")])
        #expect(!parsed.isAmbiguous)
        // 有一条不完整就整段交给用户。
        let broken = try request(envelope(["url": "https://h.test/a\nh.test/b"]))
        #expect(broken.links.isEmpty)
        #expect(broken.text == "https://h.test/a\nh.test/b")
    }

    @Test func repeatedLinksAreKeptOnce() throws {
        let list = "https://h.test/a\nhttps://h.test/b\n https://h.test/a"
        #expect(try request(envelope(["url": list])).links.map(\.url) == ["https://h.test/a", "https://h.test/b"])
        // 去重后只剩一条，文件名就有了归属。
        let single = try request(envelope(["url": "https://h.test/a\nhttps://h.test/a", "filename": "a.zip"]))
        #expect(single.links == [CaptureLink("https://h.test/a", fileName: "a.zip")])
        #expect(!single.isAmbiguous)
    }

    @Test(arguments: [
        envelope(["url": "https://h.test/a", "future": "1"]),
        envelope(["url": "https://h.test/a", "dir": "/a", "saveDir": "/b"]),
        envelope(["url": "https://h.test/a", "autoStart": "yes"]),
        envelope(["url": "https://h.test/a", "headers": "{"]),
        envelope(["url": "https://h.test/a", "cookies": "a\r\nX: 1"]),
        envelope(["url": "https://h.test/a\nhttps://h.test/b", "filename": "a.zip"]),
        envelope(["url": "https://h.test/a\nhttps://h.test/b", "cookies": "sid=1"]),
        "fluxdown://other?url=https%3A%2F%2Fh.test%2Fa",
    ])
    func unclearRequestsAreNeverAutomatic(_ url: String) throws {
        #expect(try request(url).isAmbiguous)
    }

    @Test func anExplicitDirectoryIsFinal() throws {
        let parsed = try request(envelope(["url": "https://h.test/a", "dir": "/d", "filename": "../x/a.zip"]))
        #expect(parsed.saveDir == "/d")
        #expect(parsed.links.first?.fileName == "a.zip")
    }

    @Test func openingWithoutALinkDoesNothing() throws {
        for url in ["fluxdown://", "fluxdown://download?url="] {
            let url = try #require(URL(string: url))
            #expect(CaptureRequest.parse(url, extraPrefixes: peerPrefixes) == nil)
        }
    }

    @Test func extraLinksNeedTheirPrefix() throws {
        let magnet = "magnet:?xt=urn:btih:abc&tr=http://t.test"
        #expect(try request(magnet).links == [CaptureLink(magnet)])
        #expect(try request(envelope(["url": magnet])).links == [CaptureLink(magnet)])
        let mixed = "https://h.test/a\n\(magnet)"
        for (url, text) in [(magnet, magnet), (envelope(["url": magnet]), magnet), (envelope(["url": mixed]), mixed)] {
            let parsed = try request(url, extraPrefixes: [])
            #expect(parsed.text == text)
            #expect(parsed.links.isEmpty)
            #expect(parsed.isAmbiguous)
        }
    }

    @Test func encodedFieldSeparatorsAreRestored() throws {
        let parsed = try request("ed2k://%7Cfile%7Ca.zip%7C1%7C00%7C/")
        #expect(parsed.links == [CaptureLink("ed2k://|file|a.zip|1|00|/")])
    }

    @Test(arguments: ["h.test:8080/a", "link:https://h.test/a", "thunder://QUFodHRw", "a b", "mailto:a@h.test"])
    func editableTextIsHandedToTheUser(_ text: String) throws {
        let parsed = try request(envelope(["url": text]))
        #expect(parsed.text == text)
        #expect(parsed.links.isEmpty)
    }

    /// 粘着说明文字的网址不能自动下载：那是错误的地址。
    @Test(arguments: [
        "https://h.test/1.zip，密码123", "https://h.test/1.zip。", "（https://h.test/1.zip）", "https://h.test/1.zip\"",
        "https://h.test/1.zip>", "https://h.test/1.zip)", "https://h.test/1.zip,", "https://h.test/1.zip、https://h.test/2.zip",
        "https://h.test/a\nhttps://h.test/b，密码123", "magnet:?xt=urn:btih:abc，密码123",
        "https://h.test/1.zip,https://h.test/2.zip", "ed2k://|file|a b.zip|1|00|/ 密码123",
        "magnet:?xt=urn:btih:abc&dn=a b https://h.test/b", "https://h.test/1.zip,thunder://QUFodHRw",
        // 界面靠原文说明哪些文字没有用上。
        "https://h.test/My Holiday Video.mp4", "'https://h.test/1.zip'", "**https://h.test/1.zip**",
        "https://h.test/get?name=My Movie.mkv&token=abc", "https://h.test/1.zip?sign=abc 大小 1.2GB",
        "thunder://QUFodHRw https://h.test/1.zip", "https://h.test/1.zip\nsftp://h.test/2.zip",
        "curl -b 'sid=1' -x http://p.test:1 https://h.test/1.zip", "aria2c https://h.test/1.zip", "wget https://h.test/1.zip",
        "ed2k://|file|a.zip|1|00", "ed2k://|file|a.zip|1|00|",
    ])
    func linksGluedToTextAreNeverAutomatic(_ text: String) throws {
        let parsed = try request(envelope(["url": text]))
        #expect(parsed.text == text)
        #expect(parsed.links.isEmpty)
        #expect(parsed.isAmbiguous)
    }

    @Test(arguments: [
        "https://h.test/下载/文件(1).zip", "https://h.test/a?list[]=1", "ed2k://|file|电影，第 1 集（完）.mkv|1|00|/",
        "https://h.test/a?mirrors=x,https://h.test/b", "magnet:?xt=urn:btih:abc&ws=x,https://h.test/b",
        "magnet:?xt=urn:btih:abc&dn=电影，第 1 集（完）!", "https://h.test/d/《流浪地球》4K.mkv", "https://h.test/it's*1.zip",
    ])
    func punctuationInsideALinkIsKept(_ link: String) throws {
        let parsed = try request(envelope(["url": link]))
        #expect(parsed.links == [CaptureLink(link)])
        #expect(!parsed.isAmbiguous)
    }
}

extension CaptureParsingTests {
    @Test(arguments: [(8192, false), (8193, true)])
    func overlongLinksAreConfirmedWhole(_ length: Int, isAmbiguous: Bool) throws {
        let base = "https://h.test/"
        let link = base + String(repeating: "a", count: length - base.count)
        let parsed = try request(envelope(["url": link]))
        #expect(parsed.links == [CaptureLink(link)])
        #expect(parsed.isAmbiguous == isAmbiguous)
    }

    /// 界面靠原文比对，一个字符都不能改。
    @Test func theOriginalTextIsUntouched() throws {
        let text = " 看\u{200B} https://h.test/1.zip\r\n\thttps://h.test/2.apk \u{FEFF}"
        let parsed = try request(envelope(["url": text]))
        #expect(parsed.json["text"] == .string(text))
        #expect(parsed.json["suggestedTarget"] == .null)
    }

    @Test func invisibleCharactersAreNotPartOfALink() throws {
        let single = try request(envelope(["url": "\u{FEFF}https://h.test/1.zip\u{200B}"]))
        #expect(single.links == [CaptureLink("https://h.test/1.zip")])
        #expect(!single.isAmbiguous)
        let list = try request(envelope(["url": "https://h.test/1.zip\u{200B}\n\u{2060}https://h.test/1.zip\nhttps://h.test/2.zip"]))
        #expect(list.links.map(\.url) == ["https://h.test/1.zip", "https://h.test/2.zip"])
        let sources = "ed2k://|file|a.zip|1|00|/|sources,1.2.3.4:4662|/"
        #expect(try request(envelope(["url": sources])).links == [CaptureLink(sources)])
        let blank = try #require(URL(string: envelope(["url": "\u{200B}"])))
        #expect(CaptureRequest.parse(blank, extraPrefixes: peerPrefixes) == nil)
    }
}

/// 从文字里取链接，三端共用一组用例。
@Suite struct TextLinkTests {
    struct Case: Decodable, CustomTestStringConvertible {
        let name: String
        let text: String
        let links: [String]
        /// 只属于界面输入框的规则。
        let formOnly: Bool?
        /// 免打扰时也要带着原文去确认。
        let confirm: Bool?

        var testDescription: String { name }
    }

    private static func allCases() throws -> [Case] {
        let app = URL(filePath: #filePath).appending(path: "../../../../..").standardizedFileURL
        let file = app.appending(path: "src/features/newtask/__tests__/text-links.json")
        return try JSONDecoder().decode([Case].self, from: Data(contentsOf: file))
    }

    /// 外壳不认识 `thunder://`，但它在文字里的边界与别的链接相同。
    @Test(arguments: try allCases().filter { $0.formOnly != true })
    func everyLinkIsFoundAndCutWhereItEnds(_ example: Case) {
        let syntax = DownloadLink(extraPrefixes: peerPrefixes + ["thunder://"])
        #expect(syntax.links(in: example.text) == example.links)
    }

    @Test(arguments: try allCases().filter { $0.confirm == true })
    func textThatWouldLoseContentIsNeverAutomatic(_ example: Case) throws {
        let parsed = try request(envelope(["url": example.text]))
        #expect(parsed.text == example.text)
        #expect(parsed.links.isEmpty)
    }

    /// 耗时按平方增长时，这些要几十秒。
    @Test(arguments: [",", " ", "、"])
    func thousandsOfLinksAreFoundQuickly(_ separator: String) {
        let links = (0 ..< 5000).map { "https://h.test/files/\($0).zip" }
        let text = links.joined(separator: separator) + String(repeating: ")", count: 50000)
        var found: [String] = []
        // 取几次里最快的，不受别的进程影响。
        let elapsed = (0 ..< 5).map { _ in
            ContinuousClock().measure { found = DownloadLink(extraPrefixes: peerPrefixes).links(in: text) }
        }
        #expect(found == links)
        #expect(elapsed.min()! < .seconds(1))
    }
}

@Suite struct CaptureQueueTests {
    private final class Window {}

    private let start = ContinuousClock.now
    private let windows = [Window(), Window()]
    private var window: ObjectIdentifier { ObjectIdentifier(windows[0]) }
    private var otherWindow: ObjectIdentifier { ObjectIdentifier(windows[1]) }

    private func drain(_ queue: inout CaptureQueue) -> [[String]] {
        var groups: [[String]] = []
        while case let .deliver(request) = queue.next(for: window, at: start + .seconds(60)) {
            groups.append(request.links.map(\.url))
            _ = queue.finish(request.id, by: window)
        }
        return groups
    }

    @Test func oneRequestAtATimeAndTheOpenOneIsNeverChanged() throws {
        var queue = CaptureQueue()
        let later = start + .seconds(60)
        queue.offer(try request("https://h.test/a", id: "a"), at: start)
        guard case let .deliver(first) = queue.next(for: window, at: later) else {
            Issue.record("nothing was delivered")
            return
        }
        queue.offer(try request("https://h.test/b", id: "b"), at: start)
        queue.offer(try request("https://h.test/c", id: "c"), at: start)
        #expect(queue.next(for: window, at: later) == .idle)
        #expect(queue.finish("b", by: window) == nil)
        #expect(queue.finish("a", by: window) == first)
        #expect(drain(&queue) == [["https://h.test/b", "https://h.test/c"]])
    }

    @Test func anUnfinishedWindowDoesNotBlockAnother() throws {
        var queue = CaptureQueue()
        let later = start + .seconds(60)
        let first = try request("https://h.test/a", id: "a")
        let second = try request("https://h.test/b", id: "b")
        queue.offer(first, at: start)
        #expect(queue.next(for: window, at: later) == .deliver(first))
        queue.offer(second, at: start)
        #expect(queue.next(for: otherWindow, at: later) == .deliver(second))
        #expect(queue.finish("a", by: otherWindow) == nil)
        #expect(queue.finish("b", by: otherWindow) == second)
        #expect(queue.finish("a", by: window) == first)
    }

    @Test func aClosedWindowHandsItsRequestToTheNextOne() throws {
        var queue = CaptureQueue()
        let later = start + .seconds(60)
        let first = try request("https://h.test/a", id: "a")
        queue.offer(first, at: start)
        #expect(queue.next(for: window, at: later) == .deliver(first))
        queue.offer(try request(envelope(["url": "https://h.test/b", "cookies": "sid=1"]), id: "b"), at: start)
        queue.release(window)
        #expect(queue.next(for: otherWindow, at: later) == .deliver(first))
        #expect(queue.finish("a", by: window) == nil)
    }

    @Test func aBatchSharingOneContextKeepsEachFileName() throws {
        var queue = CaptureQueue()
        for name in ["a", "b"] {
            let url = envelope(["url": "https://h.test/\(name)", "filename": "\(name).zip", "cookies": "sid=1"])
            queue.offer(try request(url, id: name), at: start)
        }
        guard case let .deliver(merged) = queue.next(for: window, at: start + .seconds(1)) else {
            Issue.record("nothing was delivered")
            return
        }
        #expect(merged.id == "a")
        #expect(merged.cookies == "sid=1")
        #expect(merged.links.map(\.fileName) == ["a.zip", "b.zip"])
    }

    @Test func onlyInterchangeableContextsAreMerged() throws {
        var queue = CaptureQueue()
        let base = try request("https://h.test/base")
        var routed = try request("https://h.test/routed")
        routed.suggestedTarget = "cloud:pc"
        var unavailable = try request("https://h.test/unavailable")
        unavailable.suggestedTarget = "cloud:pc"
        unavailable.routingError = .targetUnavailable
        var failed = try request("https://h.test/failed")
        failed.failure = BridgeFailure(.timeout, "", text: "超时")
        #expect(failed.json["failure"] == ["code": "timeout", "message": "", "text": "超时"])
        let cookie = try request(envelope(["url": "https://h.test/cookie", "cookies": "sid=1"]))
        let all = [base, cookie, routed, unavailable, failed, base, base]
        for item in all { queue.offer(item, at: start) }
        #expect(drain(&queue) == all.map { $0.links.map(\.url) })
    }

    @Test func aBurstIsBounded() throws {
        var queue = CaptureQueue()
        for index in 0 ..< 5 {
            let now = start + .milliseconds(900 * index)
            queue.offer(try request("https://h.test/\(index)", id: "\(index)"), at: now)
            if index == 0 { #expect(queue.next(for: window, at: now) == .wait(until: start + .seconds(1))) }
            if index == 3 { #expect(queue.next(for: window, at: now) == .wait(until: start + .seconds(3))) }
            if index == 4 { #expect(queue.next(for: window, at: now) != .wait(until: start + .seconds(3))) }
        }
    }

    @Test func onlyTextSkipsTheHostAndIsNotDelayed() throws {
        let text = try request(envelope(["url": "mailto:a@h.test", "cookies": "sid=1", "saveDir": "/d"]))
        #expect(text.isTextOnly)
        #expect(try !request("https://h.test/a").isTextOnly)
        #expect(!CaptureRequest(torrents: [TorrentToken(token: "k", name: "a", size: 1)]).isTextOnly)

        var queue = CaptureQueue()
        queue.offer(text, at: start)
        #expect(queue.next(for: window, at: start) == .deliver(text))
        #expect(text.json["failure"] == .null)
    }

    @Test func filesAreNotDelayed() {
        var queue = CaptureQueue()
        let files = CaptureRequest(id: "t", torrents: [TorrentToken(token: "k", name: "a", size: 1)])
        queue.offer(files, at: start)
        #expect(queue.next(for: window, at: start) == .deliver(files))
    }
}

@Suite struct CaptureHostWaitTests {
    @Test func aLostConnectionIsRetriedOnceThenAwaited() {
        var wait = CaptureHostWait()
        #expect(wait.next(.opening, isCurrentHost: true, isExpired: false) == .wait)
        #expect(wait.next(.reconnecting, isCurrentHost: true, isExpired: false) == .retry)
        #expect(wait.next(.reconnecting, isCurrentHost: true, isExpired: false) == .wait)
        #expect(wait.next(.live, isCurrentHost: true, isExpired: false) == .ready)
    }

    @Test func waitingEndsWithTheReason() {
        let refused = BridgeFailure(.unauthorized, "")
        var wait = CaptureHostWait()
        #expect(wait.next(.live, isCurrentHost: false, isExpired: false) == .switched)
        #expect(wait.next(.failed(refused), isCurrentHost: true, isExpired: true) == .failed(refused))
        #expect(wait.next(.live, isCurrentHost: true, isExpired: true) == .ready)
        for (connection, code) in [
            (CaptureHostWait.Connection.ended, BridgeFailure.Code.unavailable),
            (.opening, .timeout), (.reconnecting, .timeout),
        ] {
            guard case let .failed(failure) = wait.next(connection, isCurrentHost: true, isExpired: code == .timeout) else {
                Issue.record("still waiting")
                continue
            }
            #expect(failure.code == code)
        }
    }
}

@Suite struct CapturePlanTests {
    private let apk = "https://h.test/a.apk"
    private let zip = "https://h.test/a.zip"

    private func host(
        silent: Bool = true, rules: String = "apk=cloud:pc", isLive: Bool = true, extra: [String: JSONValue] = [:],
        saveDir: String = "/d", currentDevice: String = "me", peers: [String] = []
    ) throws -> HostProjection {
        var values: [String: JSONValue] = [
            "download.silent_download": .bool(silent), "download.capture_device_rules": .string(rules),
        ]
        values.merge(extra) { _, new in new }
        var host = HostProjection()
        _ = host.apply(
            .snapshot(CoreSnapshot(
                config: ["default_save_dir": saveDir, "default_segments": "8"], queueIds: ["main"],
                cloudDevices: [CoreDevice(id: "pc"), CoreDevice(id: currentDevice, isCurrent: true)] + peers.map { CoreDevice(id: $0) },
                linkDevices: [CoreDevice(id: "fp")] + peers.map { CoreDevice(id: $0) },
                sections: [CoreSection.preferences: try JSONValue.object(["values": .object(values)]).jsonText()]
            )),
            now: 0
        )
        if !isLive { _ = host.apply(.stale, now: 0) }
        return host
    }

    private func makePlan(_ request: CaptureRequest, host: HostProjection, phone: ThisPhone? = nil) -> CapturePlan {
        CapturePlan.make(request, host: host, phone: phone)
    }

    /// 名册里有这部手机的远端主机。
    private func nas(silent: Bool = true, rule: String) throws -> HostProjection {
        try host(silent: silent, rules: "apk=\(rule)", currentDevice: "nas", peers: ["f00d", "phone"])
    }

    private func thisPhone(credential: String = "fdl1.f00d.mac", isLive: Bool = true) throws -> ThisPhone {
        ThisPhone(
            credential: credential,
            local: try host(silent: false, rules: "", isLive: isLive, saveDir: "/phone", currentDevice: "phone")
        )
    }

    private func confirmed(_ plan: CapturePlan) throws -> [CaptureRequest] {
        guard case let .confirm(groups) = plan else { throw BridgeFailure.invalid("not a confirmation") }
        return groups
    }

    @Test func silentDownloadGoesToTheMatchedDeviceOnly() throws {
        let named = try request(envelope(["url": apk, "filename": "b.apk"]))
        guard case let .dispatch(cloud) = makePlan(named, host: try host()),
              case let .dispatch(link) = makePlan(try request(apk), host: try host(rules: "zip,.APK=link:fp"))
        else {
            Issue.record("expected dispatches")
            return
        }
        #expect(cloud.method == "agent.remote.dispatch")
        #expect(cloud.target == "cloud:pc")
        #expect(cloud.params == ["toDevice": "pc", "url": .string(apk), "fileName": "b.apk", "nameIsHint": true])
        #expect(link.method == "agent.link.dispatch")
        #expect(link.params == ["fingerprint": "fp", "url": .string(apk)])
    }

    @Test func silentDownloadUsesHostDefaults() throws {
        let named = try request(envelope(["url": zip, "filename": "b.zip", "cookies": "sid=1"]))
        guard case let .create(task) = makePlan(named, host: try host()) else {
            Issue.record("expected a task")
            return
        }
        #expect(task.saveDir == "/d")
        #expect(task.params["_offeredSaveDir"] == "/d")
        #expect(task.params["nameIsHint"] == true)
        let fields = task.params["request"]
        #expect(fields?["segments"] == 8)
        #expect(fields?["queueId"] == "main")
        #expect(fields?["cookies"] == "sid=1")
    }

    @Test(arguments: ["cloud:gone", "cloud:me", "link:gone"])
    func anUnavailableDeviceIsKeptAsTheSuggestion(_ target: String) throws {
        let group = try confirmed(makePlan(try request(apk), host: try host(rules: "apk=\(target)")))[0]
        #expect(group.suggestedTarget == target)
        #expect(group.routingError == .targetUnavailable)
    }

    @Test(arguments: [["cookies": "sid=1"], ["referrer": "https://h.test"], ["headers": #"{"A":"1"}"#], ["future": "1"]])
    func localContextStaysOnThisHost(_ field: [String: String]) throws {
        let (name, value) = try #require(field.first)
        let group = try confirmed(makePlan(try request(envelope(["url": apk, name: value])), host: try host()))[0]
        #expect(group.suggestedTarget == nil)
        #expect(group.routingError == .contextRequired)
    }

    // 名为 `thisPhone…`、`plainAccessKey…`、`requestWithLogin…` 的用例与 Android `CapturePlannerTest` 同名对应。

    private func taskHere(_ url: String, rule: String) throws -> SilentTask {
        guard case let .createOnPhone(task) = makePlan(try request(url), host: try nas(rule: rule), phone: try thisPhone()) else {
            throw BridgeFailure.invalid("not created on this phone: \(rule)")
        }
        return task
    }

    @Test func thisPhoneByFingerprintDownloadsHere() throws {
        // 目录取手机的，不是远端主机的。
        #expect(try taskHere(apk, rule: "link:f00d").saveDir == "/phone")
    }

    @Test func thisPhoneByCloudDeviceDownloadsHere() throws {
        #expect(try taskHere(apk, rule: "cloud:phone").saveDir == "/phone")
    }

    @Test(arguments: ["link:f00d", "cloud:phone"])
    func requestWithLoginCanStayOnThisPhone(_ rule: String) throws {
        let login = envelope(["url": apk, "cookies": "sid=1; b=2", "headers": #"{"A":"1"}"#])
        let fields = try taskHere(login, rule: rule).params["request"]
        #expect(fields?["cookies"] == "sid=1; b=2")
        #expect(fields?["headers"] == ["A": "1"])
    }

    @Test func thisPhoneNotConnectedIsUnavailable() throws {
        for phone in [try thisPhone(isLive: false), ThisPhone(credential: "fdl1.f00d.mac", local: nil)] {
            let group = try confirmed(makePlan(try request(apk), host: try nas(rule: "link:f00d"), phone: phone))[0]
            #expect(group.suggestedTarget == "link:f00d")
            #expect(group.routingError == .targetUnavailable)
        }
    }

    @Test func thisPhoneIsOnlySuggestedWhenConfirming() throws {
        let silent = try nas(rule: "link:f00d")
        let login = try request(envelope(["url": apk, "cookies": "sid=1"]))
        let declined = try request(envelope(["url": apk, "autoStart": "0"]))
        let unclear = try request(envelope(["url": apk, "future": "1"]))
        let several = try request(envelope(["url": "\(apk)\nhttps://h.test/b.apk"]))
        let cases = [(login, try nas(silent: false, rule: "link:f00d")), (declined, silent), (unclear, silent), (several, silent)]
        for (request, host) in cases {
            let groups = try confirmed(makePlan(request, host: host, phone: try thisPhone()))
            #expect(groups.map(\.suggestedTarget) == ["link:f00d"])
            #expect(groups.map(\.routingError) == [nil])
        }
    }

    @Test func otherDevicesAreStillReachedThroughTheHost() throws {
        for rule in ["cloud:pc", "link:fp"] {
            guard case let .dispatch(order) = makePlan(try request(apk), host: try nas(rule: rule), phone: try thisPhone()) else {
                Issue.record("\(rule) was not dispatched")
                continue
            }
            #expect(order.target == rule)
        }
    }

    @Test(arguments: ["f00d", "key.f00d.mac", "fdl1.f00d", "fdl1.f00d.mac.x", "fdl1..mac", "fdl1.f00d."])
    func plainAccessKeyDoesNotIdentifyThisPhone(_ credential: String) throws {
        let phone = try thisPhone(credential: credential)
        guard case .dispatch = makePlan(try request(apk), host: try nas(rule: "link:f00d"), phone: phone) else {
            Issue.record("expected the usual dispatch")
            return
        }
    }

    @Test func theLocalEngineIsAwaitedOnlyWhenItMatters() throws {
        let phone = ThisPhone(credential: "fdl1.f00d.mac", local: nil)
        for (rule, isNeeded) in [("link:f00d", true), ("cloud:phone", true), ("link:fp", false)] {
            #expect(try CapturePlan.needsPhone(request(apk), host: nas(rule: rule), phone: phone) == isNeeded)
            #expect(try !CapturePlan.needsPhone(request(zip), host: nas(rule: rule), phone: phone))
        }
    }

    @Test func confirmationKeepsTheSuggestedDevice() throws {
        let declined = try request(envelope(["url": apk, "autoStart": "0"]))
        for plan in [makePlan(try request(apk), host: try host(silent: false)), makePlan(declined, host: try host())] {
            let group = try confirmed(plan)[0]
            #expect(group.suggestedTarget == "cloud:pc")
            #expect(group.routingError == nil)
        }
    }

    @Test func severalLinksAreConfirmedAndGroupedByDevice() throws {
        let second = "https://h.test/b.apk"
        let list = try request(envelope(["url": "\(apk)\n\(zip)\n\(second)"]))
        let groups = try confirmed(makePlan(list, host: try host()))
        #expect(groups.map { $0.links.map(\.url) } == [[apk, second], [zip]])
        #expect(groups.map(\.suggestedTarget) == ["cloud:pc", nil])
        #expect(groups[0].id != groups[1].id)
        // 带着原文时，界面会在每张里重复添加。
        #expect(groups.allSatisfy { $0.json["text"] == .null })
    }

    @Test func onlyACheckedDirectoryIsUsedSilently() throws {
        var fixed = try request(envelope(["url": apk, "dir": "/d/apps", "autoStart": "1"]))
        fixed.saveDirState = .ready
        guard case let .create(task) = makePlan(fixed, host: try host()) else {
            Issue.record("expected a task")
            return
        }
        #expect(task.saveDir == "/d/apps")
        #expect(task.params["_offeredSaveDir"] == nil)
        for state in [CaptureRequest.SaveDirState.confirm, .unwritable] {
            fixed.saveDirState = state
            let group = try confirmed(makePlan(fixed, host: try host()))[0]
            #expect(group.suggestedTarget == nil)
            #expect(group.routingError == nil)
        }
    }

    @Test func nothingIsSentWhileTheHostIsNotLive() throws {
        #expect(try confirmed(makePlan(try request(zip), host: try host(isLive: false))).count == 1)
        let routed = try confirmed(makePlan(try request(apk), host: try host(isLive: false)))[0]
        #expect(routed.routingError == .targetUnavailable)
    }

    @Test func filesAreAlwaysConfirmed() throws {
        let files = CaptureRequest(id: "t", torrents: [TorrentToken(token: "k", name: "a", size: 1)])
        #expect(makePlan(files, host: try host()) == .confirm([files]))
    }

    @Test func savedDirectoriesComeFromTheHost() throws {
        let categories = #"[{"isBuiltin":true,"builtinType":"all","saveDir":"/x"},{"saveDir":"/d/v"}]"#
        let stored = try host(extra: ["custom_categories": .string(categories), "download.last_save_dir": "/d/last"])
        #expect(Set(stored.usedSaveDirs) == ["/d", "/d/last", "/d/v"])
    }

    @Test func directoriesOutsideTheContainerAreRejected() {
        func state(_ path: String, trusted: [String] = ["/c/docs/used"]) -> CaptureRequest.SaveDirState {
            CaptureSaveDir.state(path, container: "/c/docs", trusted: trusted)
        }
        #expect(state("/c/docs/used/a") == .ready)
        #expect(state("/c/docs/used2") == .confirm)
        #expect(state("/c/docs2") == .unwritable)
        #expect(state("relative") == .unwritable)
        #expect(state("/c/docs/a", trusted: ["/"]) == .confirm)
    }

    @Test func lostRepliesAreNotTreatedAsRejections() {
        func failure(_ code: BridgeFailure.Code, _ reason: String? = nil) -> BridgeFailure {
            BridgeFailure(code, "", detail: .init(reason: reason, retryable: false))
        }
        #expect(CaptureDelivery.isDispatchUncertain(failure(.unavailable, "dispatchDeliveryUncertain")))
        #expect(CaptureDelivery.isDispatchUncertain(failure(.cancelled)))
        #expect(!CaptureDelivery.isDispatchUncertain(failure(.unavailable)))
        #expect(!CaptureDelivery.isDispatchUncertain(failure(.conflict, "targetDeviceOffline")))

        #expect(CaptureDelivery.isCreateUncertain(failure(.unavailable), isRemote: true))
        #expect(!CaptureDelivery.isCreateUncertain(failure(.unavailable), isRemote: false))
        #expect(CaptureDelivery.isCreateUncertain(failure(.timeout), isRemote: false))
        #expect(!CaptureDelivery.isCreateUncertain(failure(.unavailable, "rpcRequestNotSubmitted"), isRemote: true))
        #expect(!CaptureDelivery.isCreateUncertain(failure(.invalidArgument), isRemote: true))

        #expect(CaptureDelivery.isUploadUncertain(failure(.unavailable, "rpcReplyLost")))
        #expect(!CaptureDelivery.isUploadUncertain(failure(.unavailable)))
    }
}
