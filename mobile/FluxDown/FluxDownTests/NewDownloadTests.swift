import FluxDomain
import Foundation
import Testing

@testable import FluxDown

@Suite("LinkParser")
struct LinkParserTests {
    @Test func plainLinksOnePerLine() {
        let e = parseEntries("https://a.com/x.zip\n\nhttp://b.com/y.iso\nftp://c.org/z")
        #expect(e.map(\.url) == ["https://a.com/x.zip", "http://b.com/y.iso", "ftp://c.org/z"])
    }

    @Test func commentsAndBlankLinesSkipped() {
        let e = parseEntries("# note\n\nhttps://a.com/1\n  \n#https://skip.me")
        #expect(e.map(\.url) == ["https://a.com/1"])
    }

    @Test func optionLinesAttachToPreviousEntry() {
        let e = parseEntries("https://a.com/1\n  out=name.bin\n\tchecksum=sha-256=abc\nhttps://a.com/2")
        #expect(e.count == 2)
        #expect(e[0].fileName == "name.bin")
        #expect(e[0].checksum == "sha-256=abc")
        #expect(e[1].fileName.isEmpty)
    }

    @Test func orphanOptionLineIgnored() {
        #expect(parseEntries("  out=x.bin").isEmpty)
    }

    @Test func httpLinkMustLeadTheLineWhenStrict() {
        #expect(parseEntries("see https://a.com/x").isEmpty)
        #expect(parseEntries("HTTPS://A.com/x").map(\.url) == ["HTTPS://A.com/x"])
    }

    @Test func magnetAndEd2kAreCutFromTheirPosition() {
        let e = parseEntries("download MAGNET:?xt=urn:btih:abc&dn=n\nprefix ed2k://|file|a.iso|1|h|/")
        #expect(e.map(\.url) == ["MAGNET:?xt=urn:btih:abc&dn=n", "ed2k://|file|a.iso|1|h|/"])
    }

    @Test func looseModeFindsLinkInsideLineAndTrimsPunctuation() {
        let e = parseEntries("get it: https://a.com/x.zip), thanks\nnothing here", loose: true)
        #expect(e.map(\.url) == ["https://a.com/x.zip"])
    }

    @Test func crlfLineEndings() {
        let e = parseEntries("https://a.com/1\r\n  out=a.bin\r\nhttps://a.com/2\r\n")
        #expect(e.map(\.url) == ["https://a.com/1", "https://a.com/2"])
        #expect(e[0].fileName == "a.bin")
    }

    @Test func dedupeKeepsFirst() {
        let list = [UrlEntry(url: "u1", fileName: "a"), UrlEntry(url: "u1", fileName: "b"), UrlEntry(url: "u2")]
        #expect(list.dedupe().map(\.fileName) == ["a", ""])
    }

    @Test func toTextRoundTrips() {
        let e = UrlEntry(url: "https://a.com/1", fileName: "n.bin", checksum: "md5=ff")
        #expect(parseEntries(e.toText()) == [e])
    }

    @Test func appendSkipsExistingUrlsAndKeepsText() {
        let existing = "https://a.com/1\n  out=keep.bin\n\n"
        let result = appendEntries(existing, [UrlEntry(url: "https://a.com/1"), UrlEntry(url: "https://a.com/2")])
        #expect(result.added == 1)
        #expect(result.text == "https://a.com/1\n  out=keep.bin\nhttps://a.com/2")
        #expect(appendEntries("", [UrlEntry(url: "u")]).text == "u")
    }

    @Test func protocolDetection() {
        #expect(protocolOf("magnet:?xt=1") == .bt)
        #expect(protocolOf("torrent-file://abc") == .bt)
        #expect(protocolOf("ED2K://|file|") == .ed2k)
        #expect(protocolOf("ftp://h/f") == .ftp)
        #expect(protocolOf("https://h/v.m3u8?token=1") == .hls)
        #expect(protocolOf("https://h/v.mp4") == .http)
    }

    @Test func inferredNames() {
        #expect(inferName(UrlEntry(url: "https://h/a%20b.zip?x=1#f")) == "a b.zip")
        #expect(inferName(UrlEntry(url: "https://example.com/")) == "example.com")
        #expect(inferName(UrlEntry(url: "https://h/x", fileName: "out.bin")) == "out.bin")
        #expect(inferName(UrlEntry(url: "magnet:?xt=urn:btih:ABCDEF1234567890&dn=My+Show%21")) == "My+Show!")
        #expect(inferName(UrlEntry(url: "magnet:?xt=urn:btih:ABCDEF1234567890")) == "magnet:ABCDEF123456")
        #expect(inferName(UrlEntry(url: "ed2k://|file|f%20x.iso|100|h|/")) == "f x.iso")
    }

    @Test func hostExtraction() {
        #expect(hostOrNull("https://www.example.com:8080/a") == "example.com")
        #expect(hostOrNull("ftp://user:pw@files.org/a") == "files.org")
        #expect(hostOrNull("magnet:?xt=1") == nil)
    }

    @Test func uaPresetDetection() {
        #expect(detectUaPreset("") == taskUaDefault)
        #expect(detectUaPreset(uaPresetValue("firefox")) == "firefox")
        #expect(detectUaPreset("curl/8") == taskUaCustom)
    }

    @Test func checksumHelpers() {
        #expect(checksumSpec(algorithm: "md5", hash: "  ") == "")
        #expect(checksumSpec(algorithm: "sha-1", hash: " ab ") == "sha-1=ab")
        #expect(checksumHexValid(""))
        #expect(checksumHexValid(String(repeating: "a", count: 64)))
        #expect(!checksumHexValid(String(repeating: "g", count: 64)))
        #expect(!checksumHexValid("abc"))
    }

    @Test func proxyWire() {
        #expect(ProxyChoice.follow.wire(manualUrl: "m", customUrl: "c") == "")
        #expect(ProxyChoice.direct.wire(manualUrl: "m", customUrl: "c") == "direct://")
        #expect(ProxyChoice.system.wire(manualUrl: "m", customUrl: "c") == "system://")
        #expect(ProxyChoice.globalManual.wire(manualUrl: "m", customUrl: "c") == "m")
        #expect(ProxyChoice.custom.wire(manualUrl: "m", customUrl: " c ") == "c")
    }

    @Test func manualProxyUrlBuilding() {
        #expect(manualProxyUrl([:]) == "")
        #expect(manualProxyUrl(["proxy_host": "h", "proxy_port": "0"]) == "")
        #expect(manualProxyUrl(["proxy_host": "h", "proxy_port": "8080"]) == "http://h:8080")
        let full = manualProxyUrl([
            "proxy_type": "socks5", "proxy_host": "h", "proxy_port": "1080",
            "proxy_username": "u@x", "proxy_password": "p w",
        ])
        #expect(full == "socks5://u%40x:p%20w@h:1080")
    }

    @Test func saveDirValidation() {
        #expect(isValidSaveDir(""))
        #expect(isValidSaveDir("/var/mobile"))
        #expect(isValidSaveDir("C:\\Downloads"))
        #expect(isValidSaveDir("D:/x"))
        #expect(isValidSaveDir("\\\\nas\\share"))
        #expect(!isValidSaveDir("relative/dir"))
        #expect(!isValidSaveDir("C:"))
    }
}

#if FULL_FLAVOR
@Suite("BtFileTree")
struct BtFileTreeTests {
    private let files = [
        BtFile(index: 0, path: "root.txt", size: 1),
        BtFile(index: 1, path: "B/two.bin", size: 20),
        BtFile(index: 2, path: "a/x/deep.bin", size: 300),
        BtFile(index: 3, path: "a/one.bin", size: 4000),
    ]

    @Test func foldersFirstInOriginalSiblingOrderAndSizesAccumulate() throws {
        let root = buildBtTree(files)
        let rows = flattenBtTree(root, collapsed: [])
        #expect(rows.map(\.id) == ["d:B", "f:1", "d:a", "d:a/x", "f:2", "f:3", "f:0"])
        #expect(root.size == 4321)
        let a = try folder("a", in: root)
        #expect(a.indices.sorted() == [2, 3])
        #expect(a.size == 4300)
    }

    @Test func collapsedFolderHidesDescendants() {
        let rows = flattenBtTree(buildBtTree(files), collapsed: ["a"])
        #expect(rows.map(\.id) == ["d:B", "f:1", "d:a", "f:0"])
    }

    @Test func triStateFolder() throws {
        let a = try folder("a", in: buildBtTree(files))
        #expect(btFolderState(a, selected: []) == .off)
        #expect(btFolderState(a, selected: [2]) == .mixed)
        #expect(btFolderState(a, selected: [2, 3]) == .on)
    }

    private func folder(_ path: String, in root: BtFolderNode) throws -> BtFolderNode {
        try #require(root.children.lazy.compactMap { node -> BtFolderNode? in
            guard case let .folder(folder) = node, folder.path == path else { return nil }
            return folder
        }.first)
    }

    @Test func defaultCollapseOnlyForLargeLists() {
        let root = buildBtTree(files)
        #expect(defaultCollapsedFolders(root, fileCount: 4).isEmpty)
        #expect(defaultCollapsedFolders(root, fileCount: 61) == ["a/x"])
    }

    @Test func initialSelectionFallsBackToAll() {
        #expect(initialBtSelection(files: files, defaultIndices: [1, 99]) == [1])
        #expect(initialBtSelection(files: files, defaultIndices: []) == [0, 1, 2, 3])
        #expect(initialBtSelection(files: files, defaultIndices: [99]) == [0, 1, 2, 3])
    }
}
#endif

@Suite("Remembered download category")
@MainActor
struct NewDownloadCategoryMemoryTests {
    private let category = CustomCategoryDto(
        id: "custom:完整-id", name: "分类", position: 0, saveDir: #"D:\下载  2024\Programs"#
    )

    private func state(mode: JSONValue?, categories: [CustomCategoryDto]? = nil) throws -> HostState {
        var state = HostState()
        state.config["default_save_dir"] = "/default"
        var values = [CustomCategoryDto.preferenceKey: CustomCategoryDto.preferenceValue(categories ?? [category])]
        if let mode { values[SaveDirCategoryMode.preferenceKey] = mode }
        state.sections[HostSection.agentPreferences] = try ProtocolJSON.encode(
            AgentPreferencesDto(values: values), what: "category memory test"
        )
        return state
    }

    @Test func formsRestoreExplicitModeAndNeverAuthorizeAutomaticRouting() throws {
        for mode: SaveDirCategoryMode in [.noCategory, .category(category.id)] {
            let form = NewDownloadForm(prefill: "https://example.com/movie.mp4", state: try state(mode: mode.preferenceValue))
            #expect(form.categoryState.mode == mode)
            #expect(form.categoryModeToRemember == mode)
            #expect(form.saveDir == (mode == .noCategory ? "/default" : category.saveDir))
            let request = try #require(form.buildRequests(startPaused: false, queue: "", manualProxy: "").first)
            #expect(request.offeredSaveDir == nil)
            #expect(request.saveDir == form.saveDir)
            #if FULL_FLAVOR
            let base = try #require(ManifestBaseOptions(request: request, categoryModeToRemember: form.categoryModeToRemember))
            #expect(base.categoryModeToRemember == mode)
            #expect(base.offeredSaveDir == nil)
            #expect(base.saveDir == form.saveDir)
            #endif
        }
    }

    @Test func missingInvalidAndUnavailableModesFallBackToAutomaticRouting() throws {
        for value: JSONValue? in [nil, .bool(true), .string("invalid"), .string("category:deleted")] {
            let form = NewDownloadForm(prefill: "https://example.com/file.zip", state: try state(mode: value))
            #expect(form.categoryState.mode == .auto)
            let request = try #require(form.buildRequests(startPaused: true, queue: "", manualProxy: "").first)
            #expect(request.offeredSaveDir == "/default")
        }
        let none = NewDownloadForm(prefill: "", state: try state(mode: .string("none"), categories: []))
        #expect(none.categoryState.mode == .noCategory)
        #expect(none.saveDir == "/default")
    }

    @Test func capturedSaveDirectoryDoesNotReplaceRememberedCategoryUnlessCategoryChanges() throws {
        let capture = ExternalCapture(try #require(URL(string:
            "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&saveDir=%2Fexplicit"
        )))
        let form = NewDownloadForm(
            state: try state(mode: .string("category:" + category.id)),
            confirmation: CaptureConfirmation(capture, sessionGeneration: 1)
        )
        let request = try #require(form.buildRequests(startPaused: false, queue: "", manualProxy: "").first)
        #expect(form.categoryState.mode == .noCategory)
        #expect(request.saveDir == "/explicit")
        #expect(request.offeredSaveDir == nil)
        #expect(form.categoryModeToRemember == nil)
        #if FULL_FLAVOR
        let base = try #require(ManifestBaseOptions(request: request, categoryModeToRemember: form.categoryModeToRemember))
        #expect(base.categoryModeToRemember == nil)
        #endif

        let session = UnavailableSession(HostError(.unavailable))
        form.selectCategory(.category("deleted"), options: [category], session: session)
        #expect(form.categoryModeToRemember == nil)
        form.selectCategory(.category(category.id), options: [category], session: session)
        #expect(form.categoryModeToRemember == .category(category.id))
        form.selectCategory(.noCategory, options: [category], session: session)
        #expect(form.categoryModeToRemember == .noCategory)
    }

    @Test func separateHostSnapshotsRestoreTheirOwnModes() throws {
        let first = NewDownloadForm(prefill: "", state: try state(mode: .string("none")))
        let second = NewDownloadForm(prefill: "", state: try state(mode: .string("category:" + category.id)))
        let third = NewDownloadForm(prefill: "", state: try state(mode: nil))
        #expect(first.categoryState.mode == .noCategory)
        #expect(second.categoryState.mode == .category(category.id))
        #expect(third.categoryState.mode == .auto)
    }
}

@MainActor
struct NewDownloadRecordingTests {
    @Test func unsupportedRecordingIdentifiesTheOldHostEvenWhenItsMessageWasReplaced() {
        for message in ["method not found", "agent RPC failed", ""] {
            let error = HostError(.unsupported, message: message)
            #expect(ErrorText.creation(error, recordFlv: true) == L("recordHttpFlvUnsupported"))
            #expect(ErrorText.creation(error, recordFlv: false) == ErrorText.describe(error))
        }
        let disconnected = HostError(.unavailable)
        #expect(ErrorText.creation(disconnected, recordFlv: true) == L("localServiceDisconnected"))
    }

    @Test func onlyLostRecordingReceiptsPreventImmediateResubmission() {
        let form = NewDownloadForm(state: HostState())
        let url = "https://host.test/live"
        let lost = HostError(.unavailable, reason: "rpcReplyLost")
        form.urlText = url
        #expect(!form.consumeLostRecordingReceipt(lost))
        #expect(form.urlText == url)

        form.urlText = ""
        form.setRecording(true)
        form.urlText = url
        #expect(!form.consumeLostRecordingReceipt(HostError(.unavailable)))
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").count == 1)
        #expect(form.consumeLostRecordingReceipt(lost))
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").isEmpty)
    }

    @Test func recordingRequiresAnEmptyManualDraft() throws {
        let url = "https://host.test/video.flv#recordFlv"
        let prefilled = NewDownloadForm(prefill: url, state: HostState())
        let capture = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fvideo.flv")))
        let captured = NewDownloadForm(state: HostState(), confirmation: CaptureConfirmation(capture, sessionGeneration: 1))
        for form in [prefilled, captured] {
            form.urlText = ""
            form.setRecording(true)
            #expect(!form.recordFlv)
        }
        let manual = NewDownloadForm(state: HostState())
        manual.urlText = url
        manual.setRecording(true)
        #expect(!manual.recordFlv)
        #expect(manual.entries == [UrlEntry(url: url)])
        manual.urlText = ""
        manual.targetId = "cloud:other"
        manual.setRecording(true)
        #expect(!manual.recordFlv)
        manual.targetId = nil
        manual.advanced.checksumHex = "ac"
        manual.setRecording(true)
        #expect(!manual.recordFlv)
    }

    @Test func recordingRejectsWholeInvalidDraftsBeforeDedupe() {
        let form = NewDownloadForm(state: HostState())
        form.setRecording(true)
        let url = "https://host.test/live"
        for invalid in [
            "", "http://", "https:///live", "ftp://host.test/file", "magnet:?xt=urn:btih:x",
            "\(url)\n\(url)", "\(url) https://host.test/other", "\(url)\r\n  out=a.flv", "\(url)\n# comment",
            "\(url)\n  checksum=sha256=aa", "prefix \(url)"
        ] {
            form.urlText = invalid
            #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").isEmpty)
        }
        form.urlText = url
        form.advanced.checksumHex = String(repeating: "a", count: 64)
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").isEmpty)
    }

    @Test func recordingPredictsFinalNameWithoutRewritingTheDraft() throws {
        let form = NewDownloadForm(state: HostState())
        form.setRecording(true)
        form.urlText = "https://example.com/channel"
        let entry = try #require(form.entries.first)
        #expect(form.filenameText(for: entry) == "live.flv")
        #expect(form.categoryPredictionKey == "live.flv\n" + entry.url)
        let longName = String(repeating: "配信  بث  ", count: 48) + "e\u{301}.tar.gz"
        for (draft, output) in [
            (longName, longName + ".flv"),
            ("节目", "节目.flv"), ("  جلسة.FlV  ", "جلسة.FlV"), ("name.mpd", "name.mpd.flv"),
            ("flv", "flv.flv"), (".FLV", ".FLV"), ("name.", "name..flv"), ("", "live.flv")
        ] {
            form.editFilename(draft, for: entry)
            #expect(form.filenameText(for: entry) == draft)
            #expect(form.categoryPredictionKey == output + "\n" + entry.url)
            let request = try #require(form.buildRequests(startPaused: false, queue: "", manualProxy: "").first)
            #expect(request.fileName == draft.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        form.finishFilenameEditing()
        #expect(form.filenameText(for: entry) == "live.flv")
    }

    @Test func rangeHeadersBlockOnlyRecordingsIncludingQueuedStarts() {
        let form = NewDownloadForm(state: HostState())
        form.advanced.headers = [HeaderDraft(id: 0, key: "Range", value: "bytes=0-")]
        form.urlText = "https://example.com/channel"
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").first?.headers["Range"] == "bytes=0-")
        form.urlText = ""
        form.setRecording(true)
        form.urlText = "https://example.com/channel"
        for key in ["  rAnGe ", "\tIF-RaNgE\n"] {
            form.advanced.headers = [HeaderDraft(id: 1, key: "X-Range", value: "ok"), HeaderDraft(id: 2, key: key)]
            #expect(form.recordingHeaderConflict)
            for paused in [false, true] {
                #expect(form.buildRequests(startPaused: paused, queue: "", manualProxy: "").isEmpty)
            }
        }
        form.advanced.headers.removeLast()
        #expect(!form.recordingHeaderConflict)
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").first?.headers == ["X-Range": "ok"])
    }

    @Test func oneDirectStreamPreservesSignedURLAndDestination() throws {
        var state = HostState()
        state.config["default_segments"] = "8"
        let form = NewDownloadForm(state: state)
        form.setRecording(true)
        let path = "://host.test/live?sig=%2B%2F%3D&token=" + String(repeating: "x", count: 1024)
        form.appendText("  HTTPS" + path + "\n")
        form.setRecording(false)
        #expect(form.recordFlv)
        #expect(form.dispatchItems().isEmpty)
        form.saveDir = #"D:\下载  2024\深层目录"#
        form.advanced.proxyChoice = .direct
        form.editFilename("بث  直播.flv", for: try #require(form.entries.first))
        let requests = form.buildRequests(startPaused: true, queue: "later", manualProxy: "")
        #expect(requests.count == 1)
        let request = try #require(requests.first)
        #expect(request.url == "https" + path)
        #expect(request.fileName == "بث  直播.flv")
        #expect(request.saveDir == form.saveDir)
        #expect(request.startPaused && request.queueId == "later")
        #expect(request.proxyUrl == "direct://")
        #expect(request.segments == 0)
        #expect(request.checksum.isEmpty && !request.hlsHint)
    }
}

@Suite("New download filename")
@MainActor
struct NewDownloadFilenameTests {
    @Test func automaticNameTracksLinkUntilEditedAndReturnsAfterClearing() throws {
        let form = NewDownloadForm(prefill: "https://example.com/%E6%96%87%E4%BB%B6%20%20name.tar.gz", state: HostState())
        let original = try #require(form.entries.first)
        #expect(form.filenameText(for: original) == "文件  name.tar.gz")
        form.editFilename("文件  name.tar.gz", for: original)
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").map(\.fileName) == [""])
        #expect(form.dispatchItems().map(\.fileName) == [nil])

        form.urlText = "https://example.com/draft.zip"
        let draft = try #require(form.entries.first)
        #expect(form.filenameText(for: draft) == "draft.zip")
        form.editFilename("  أرشيف 📦.tar.gz  ", for: draft)
        form.urlText = "https://example.com/new.zip"
        let updated = try #require(form.entries.first)
        #expect(form.filenameText(for: updated) == "  أرشيف 📦.tar.gz  ")
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").map(\.fileName) == ["أرشيف 📦.tar.gz"])
        #expect(form.dispatchItems().map(\.fileName) == ["أرشيف 📦.tar.gz"])

        form.editFilename("", for: updated)
        #expect(form.filenameText(for: updated).isEmpty)
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").map(\.fileName) == [""])
        #expect(form.dispatchItems().map(\.fileName) == [nil])
        form.finishFilenameEditing()
        #expect(form.filenameText(for: updated) == "new.zip")
    }

    @Test func clearingKeepsPerEntryOutAndBatchIgnoresSingleOverride() throws {
        let first = "https://example.com/a.zip\n  out=captured.tar.gz"
        let form = NewDownloadForm(prefill: first, state: HostState())
        let entry = try #require(form.entries.first)
        #expect(form.filenameText(for: entry) == "captured.tar.gz")
        form.editFilename("manual.bin", for: entry)
        form.appendText("https://example.com/b.zip\n  out=second.bin")
        #expect(form.buildRequests(startPaused: true, queue: "", manualProxy: "").map(\.fileName) == ["captured.tar.gz", "second.bin"])
        #expect(form.dispatchItems().map(\.fileName) == ["captured.tar.gz", "second.bin"])

        form.urlText = first
        form.editFilename("   ", for: entry)
        form.finishFilenameEditing()
        #expect(form.filenameText(for: entry) == "captured.tar.gz")
        #expect(form.buildRequests(startPaused: true, queue: "", manualProxy: "").map(\.fileName) == ["captured.tar.gz"])
        #expect(form.dispatchItems().map(\.fileName) == ["captured.tar.gz"])
    }
}
