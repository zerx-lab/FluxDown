import FluxDomain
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

    @Test func foldersFirstThenFilesAndSizesAccumulate() {
        let root = buildBtTree(files)
        let rows = flattenBtTree(root, collapsed: [])
        #expect(rows.map(\.id) == ["d:B", "f:1", "d:a", "d:a/x", "f:2", "f:3", "f:0"])
        #expect(root.size == 4321)
        guard case let .folder(a)? = root.children.first(where: { $0.id == "d:a" }) else {
            Issue.record("expected folder")
            return
        }
        #expect(a.indices.sorted() == [2, 3])
        #expect(a.size == 4300)
    }

    @Test func collapsedFolderHidesDescendants() {
        let rows = flattenBtTree(buildBtTree(files), collapsed: ["a"])
        #expect(rows.map(\.id) == ["d:B", "f:1", "d:a", "f:0"])
    }

    @Test func triStateFolder() {
        let root = buildBtTree(files)
        guard case let .folder(a)? = root.children.first(where: { $0.id == "d:a" }) else {
            Issue.record("expected folder")
            return
        }
        #expect(btFolderState(a, selected: []) == .off)
        #expect(btFolderState(a, selected: [2]) == .mixed)
        #expect(btFolderState(a, selected: [2, 3]) == .on)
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

    @Test func filteredFolderOnlySelectsMatchesAndRestoresCollapsedDescendantsWhenCleared() {
        let filter = BtSelectionFilter(query: "DEEP")
        let matching = filter.matchingFiles(files, categoryByIndex: [:])
        let rows = flattenBtTree(buildBtTree(matching), collapsed: [])
        #expect(rows.map(\.id) == ["d:a", "d:a/x", "f:2"])
        guard case let .folder(filtered)? = rows.first else {
            Issue.record("expected matching folder")
            return
        }
        var selected: Set<Int32> = [3]
        #expect(btFolderState(filtered, selected: selected) == .off)
        selected.formUnion(filtered.indices)
        #expect(btFolderState(filtered, selected: selected) == .on)
        let total = btSelectionSummary(files: files, selected: selected)
        #expect(total.count == 2 && total.size == 4300)
        selected.subtract(filtered.indices)
        #expect(selected == [3])

        let restored = flattenBtTree(buildBtTree(files), collapsed: ["a"])
        #expect(!restored.contains { $0.id == "f:2" || $0.id == "f:3" })
        guard case let .folder(full)? = restored.first(where: { $0.id == "d:a" }) else {
            Issue.record("expected restored folder")
            return
        }
        #expect(btFolderState(full, selected: selected) == .mixed)
        selected.formUnion(full.indices)
        #expect(selected == [2, 3])
        #expect(btFolderState(full, selected: selected) == .on)
    }

    @Test func stableThreeStateSortKeepsSparseTorrentIndices() {
        let files = [
            BtFile(index: 41, path: "Zulu.MKV", size: 3_000_000_000),
            BtFile(index: 9, path: "alpha.mkv", size: 20),
            BtFile(index: 77, path: "ALPHA.mkv", size: 20),
        ]
        let root = buildBtTree(files)
        var sort = BtSelectionSort()
        sort.toggle(.name)
        #expect(flattenBtTree(root, collapsed: [], sort: sort).map(\.id) == ["f:9", "f:77", "f:41"])
        sort.toggle(.name)
        #expect(flattenBtTree(root, collapsed: [], sort: sort).map(\.id) == ["f:41", "f:9", "f:77"])
        sort.toggle(.name)
        #expect(flattenBtTree(root, collapsed: [], sort: sort).map(\.id) == ["f:41", "f:9", "f:77"])
        sort.toggle(.size)
        #expect(flattenBtTree(root, collapsed: [], sort: sort).map(\.id) == ["f:9", "f:77", "f:41"])
        let selected: Set<Int32> = [41, 77]
        let summary = btSelectionSummary(files: files, selected: selected)
        #expect(summary.count == 2 && summary.size == 3_000_000_020)
    }

    @Test func hostCategoryExtensionSizeAndTextFiltersComposeWithoutRenumbering() {
        let files = [
            BtFile(index: 41, path: "剧集  中文/EP1.MKV", size: 500),
            BtFile(index: 7, path: "剧集  中文/Subs/EP1.ZH.SRT", size: 20),
            BtFile(index: 90, path: "剧集  中文/Subs/EP2.ass", size: 30),
            BtFile(index: 3, path: "README", size: 0),
        ]
        let categories: [Int32: String] = [41: "video", 7: "captions", 90: "captions", 3: "other"]
        let query = BtSelectionFilter(query: "  剧集  中文  ", categoryIDs: ["captions"], fileExtension: ".SRT", minimumSize: 20)
        #expect(query.matchingFiles(files, categoryByIndex: categories).map(\.index) == [7])
        let multiple = BtSelectionFilter(categoryIDs: ["video", "captions"], minimumSize: 30)
        #expect(multiple.matchingFiles(files, categoryByIndex: categories).map(\.index) == [41, 90])
        #expect(BtSelectionFilter(query: "no match").matchingFiles(files, categoryByIndex: categories).isEmpty)
    }

    @Test func oversizedTorrentTotalsSaturateAndNegativeMetadataDoesNotSubtract() {
        let files = [
            BtFile(index: 17, path: "Pack/a.mkv", size: .max),
            BtFile(index: 42, path: "Pack/b.mkv", size: .max),
            BtFile(index: 9, path: "Pack/negative.srt", size: .min),
        ]
        let tree = buildBtTree(files)
        #expect(tree.size == .max)
        guard case let .folder(pack)? = tree.children.first else {
            Issue.record("expected folder")
            return
        }
        #expect(pack.size == .max)
        let summary = btSelectionSummary(files: files, selected: [17, 42, 9])
        #expect(summary.count == 3 && summary.size == .max)
        let negativeOnly = btSelectionSummary(files: files, selected: [9])
        #expect(negativeOnly.count == 1 && negativeOnly.size == 0)
        guard case let .file(_, _, file)? = pack.children.last else {
            Issue.record("expected negative metadata file")
            return
        }
        #expect(file.size == 0)
    }

    @Test func negativeSizesSortAsZeroForBothDirectoriesAndFiles() {
        let files = [
            BtFile(index: 1, path: "Zero/a", size: 0),
            BtFile(index: 2, path: "Negative/a", size: .min),
            BtFile(index: 3, path: "Positive/a", size: 5),
            BtFile(index: 4, path: "zero", size: 0),
            BtFile(index: 5, path: "negative", size: .min),
            BtFile(index: 6, path: "positive", size: 5),
        ]
        let tree = buildBtTree(files)
        var sort = BtSelectionSort(column: .size, direction: .ascending)
        #expect(flattenBtTree(tree, collapsed: [], sort: sort).map(\.id) == [
            "d:Zero", "f:1", "d:Negative", "f:2", "d:Positive", "f:3", "f:4", "f:5", "f:6",
        ])
        sort.direction = .descending
        #expect(flattenBtTree(tree, collapsed: [], sort: sort).map(\.id) == [
            "d:Positive", "f:3", "d:Zero", "f:1", "d:Negative", "f:2", "f:6", "f:4", "f:5",
        ])
        let summary = btSelectionSummary(files: files, selected: Set(files.map(\.index)))
        #expect(summary.count == 6 && summary.size == 10)
        #expect(tree.size == 10)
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
            #expect(form.saveDir == (mode == .noCategory ? "/default" : category.saveDir))
            let request = try #require(form.buildRequests(startPaused: false, queue: "", manualProxy: "").first)
            #expect(request.offeredSaveDir == nil)
            #expect(request.saveDir == form.saveDir)
            #if FULL_FLAVOR
            let base = form.manifestBase(queue: "", manualProxy: "")
            #expect(base.categoryMode == mode)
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

    @Test func separateHostSnapshotsRestoreTheirOwnModes() throws {
        let first = NewDownloadForm(prefill: "", state: try state(mode: .string("none")))
        let second = NewDownloadForm(prefill: "", state: try state(mode: .string("category:" + category.id)))
        let third = NewDownloadForm(prefill: "", state: try state(mode: nil))
        #expect(first.categoryState.mode == .noCategory)
        #expect(second.categoryState.mode == .category(category.id))
        #expect(third.categoryState.mode == .auto)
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
