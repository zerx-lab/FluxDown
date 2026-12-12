import FluxDomain
import Foundation
import Testing
@testable import FluxDown

struct CaptureDeviceRuleTests {
    @Test func orderedSuffixRulesUseTheCapturedFilenameBeforeTheDecodedURL() throws {
        var capture = ExternalCapture(try #require(URL(string: "https://host.test/install%2EAPK?next=tool.exe")))
        let rules = "..apk=link:invalid\n .zip, .APK =cloud:first\napk=cloud:second\nexe=link:desktop"
        #expect(capture.route(rules) == "cloud:first")
        capture.fileName = "tool.EXE"
        #expect(capture.route(rules) == "link:desktop")
        capture.fileName = "no-suffix"
        #expect(capture.route(rules) == nil)
        capture.saveDir = "/local"
        #expect(capture.route(rules) == nil)
    }

    @Test func coldCaptureWaitsForPreferencesInsteadOfResolvingToThisHost() throws {
        let capture = ExternalCapture(try #require(URL(string: "https://host.test/a.zip")))
        var state = HostState()
        #expect(capture.plan(in: state) == nil)

        state.connection = .live
        state.sections[HostSection.agentPreferences] = try ProtocolJSON.encode(
            AgentPreferencesDto(values: [
                CaptureDeviceRule.preferenceKey: .string("zip=link:desktop"),
                "download.silent_download": .bool(true)
            ]), what: "capture preferences"
        )
        let ready = try #require(capture.plan(in: state))
        #expect(ready.capture.targetId == "link:desktop")
        #expect(ready.attemptSilent)

        state.connection = .stale
        let disconnected = try #require(capture.plan(in: state))
        #expect(disconnected.capture.targetId == "link:desktop")
        #expect(!disconnected.attemptSilent)
    }

    @Test func credentialsAndUnreadableEnvelopeFieldsAreNotPortable() throws {
        let credential = ExternalCapture(try #require(URL(string: "https://user:secret@host.test/a.zip")))
        #expect(!credential.canDispatchManually)
        let cookie = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&cookies=sid%3Dsecret")))
        #expect(cookie.cookies == "sid=secret")
        #expect(!cookie.canDispatchManually)
        let malformed = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&headers=%7Bbroken")))
        #expect(malformed.unsupported)
        #expect(!malformed.canDispatchManually)
        let post = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&method=POST")))
        #expect(!post.canDispatchManually)
    }

    @Test func browserFormEncodingPreservesSpacesAndLiteralPlus() throws {
        let capture = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip%3Fq%3Dx%2By&filename=My+file%2Bcopy.zip&cookies=id%3Da%2Bb%3B+token%3D1")))
        #expect(capture.link == "https://host.test/a.zip?q=x+y")
        #expect(capture.fileName == "My file+copy.zip")
        #expect(capture.cookies == "id=a+b; token=1")
    }

    @Test func embeddedProtocolIsPartOfTheCapturedHTTPSource() throws {
        let capture = ExternalCapture(try #require(URL(string: "https://host.test/a.zip?next=magnet:?xt=other")))
        #expect(capture.canDispatchManually)
        #expect(parseEntries(capture.link).map(\.url) == [capture.link])
    }

    @Test @MainActor func unsupportedEnvelopeCannotBecomeAPlainGetViaTextParsingOrEditing() throws {
        let prefix = "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip"
        for suffix in ["&method=POST", "%0Aunsupported", "%0A%20%20out%3Dother.zip", "%0Ahttps%3A%2F%2Fother.test%2Fb.zip&cookies=sid%3Dsecret"] {
            let capture = ExternalCapture(try #require(URL(string: prefix + suffix)))
            let form = NewDownloadForm(state: HostState(), confirmation: CaptureConfirmation(capture, sessionGeneration: 1))
            #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").isEmpty)
            form.urlText = "https://host.test/a.zip"
            #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").isEmpty)
        }
    }

    @Test @MainActor func onlyDefiniteDispatchRejectionsAreOfferedForCaptureRetry() async {
        let entry = UrlEntry(url: "https://host.test/dispatch.zip")
        let items = [DispatchItem(entry: entry, fileName: nil)]
        var target = DispatchTarget(kind: .cloud, deviceId: "peer", name: "Peer", online: true, defaultSaveDir: nil, pathStyle: nil)
        target.linkFingerprint = "peer-link"
        for viaLink in [false, true] {
            target.linkOnline = viaLink
            for capture in [false, true] {
                for code: HostErrorCode in [.conflict, .notFound, .unavailable, .timeout, .cancelled, .internal] {
                    let error = HostError(code, reason: code == .conflict ? "target_device_offline" : nil)
                    let agent = AgentAPI(session: UnavailableSession(error))
                    let summary = await Dispatcher.run(items, to: target, saveDir: nil, agent: agent, preserveUncertainty: capture)
                    let uncertain = capture && code != .conflict && (code != .notFound || !viaLink)
                    #expect(summary.uncertain == (uncertain ? 1 : 0))
                    #expect(summary.failedEntries == (uncertain ? [] : [entry]))
                    #expect(summary.firstError == (uncertain ? nil : error))
                }
            }
        }
    }

    #if FULL_FLAVOR
    @Test @MainActor func capturedHTTPContextSurvivesManifestPreviewAndGroupCreation() throws {
        var envelope = URLComponents()
        envelope.scheme = "fluxdown"
        envelope.host = "download"
        envelope.queryItems = [
            URLQueryItem(name: "url", value: "https://host.test/archive?file=1"),
            URLQueryItem(name: "cookies", value: "sid=secret"),
            URLQueryItem(name: "referrer", value: "https://host.test/source"),
            URLQueryItem(name: "headers", value: #"{"Authorization":"Vendor ticket","X-Old":"old"}"#)
        ]
        let capture = ExternalCapture(try #require(envelope.url))
        let form = NewDownloadForm(state: HostState(), confirmation: CaptureConfirmation(capture, sessionGeneration: 1))
        form.advanced.userAgent = "custom-agent"
        form.advanced.headers = [HeaderDraft(id: 0, key: "x-old", value: "new")]
        let request = try #require(form.buildRequests(startPaused: true, queue: "main", manualProxy: "").first)
        let base = try #require(ManifestBaseOptions(request: request, categoryModeToRemember: form.categoryModeToRemember))

        let preview = base.previewRequest
        let group = base.groupRequest(
            groupName: "Archive", queueId: "main", startPaused: true,
            items: [GroupItemRequest(resolverItem: "1", fileName: "one")], resolverPluginId: "resolver", archiveMetadata: nil
        )
        #expect(preview.url == "https://host.test/archive?file=1")
        #expect(preview.cookies == "sid=secret")
        #expect(preview.referrer == "https://host.test/source")
        #expect(preview.userAgent == "custom-agent")
        #expect(preview.extraHeaders == ["Authorization": "Vendor ticket", "x-old": "new"])
        #expect(group.sourceUrl == preview.url)
        #expect(group.cookies == preview.cookies)
        #expect(group.referrer == preview.referrer)
        #expect(group.userAgent == preview.userAgent)
        #expect(group.extraHeaders == preview.extraHeaders)
    }

    @Test func optionsThatCannotBeRepresentedDoNotAllowAManifestProbe() {
        let url = "https://host.test/archive"
        for request in [
            CreateTaskRequest(url: url, proxyUrl: "direct://"),
            CreateTaskRequest(url: url, ignoreTlsErrors: true),
            CreateTaskRequest(url: url, httpUser: "test"),
            CreateTaskRequest(url: url, checksum: "md5=abcdef")
        ] {
            #expect(ManifestBaseOptions(request: request, categoryModeToRemember: .auto) == nil)
        }
    }
    #endif

    @Test func duplicateMetadataCannotSilentlySelectAnotherSource() throws {
        let capture = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&url=https%3A%2F%2Fother.test%2Fb.zip")))
        #expect(capture.link == "https://host.test/a.zip")
        #expect(capture.unsupported)
        #expect(!capture.canDispatchManually)
    }

    @Test @MainActor func deepLinkBatchCanBeSentManuallyWithoutApplyingSuffixRuleOrCreatingDuplicates() throws {
        let first = "https://host.test/a.zip?next=magnet:?xt=embedded"
        let second = "http://other.test/b.zip"
        let capture = try deepLink(first + "\r\n" + second + "\n" + first)
        #expect(!capture.unsupported)
        #expect(capture.canDispatchManually)
        #expect(capture.route("zip=link:desktop") == nil)

        let form = NewDownloadForm(state: HostState(), confirmation: CaptureConfirmation(capture, sessionGeneration: 1))
        #expect(form.targetId == nil)
        #expect(!form.captureBlocksRemote(form.entries))
        #expect(form.dispatchItems().map(\.entry.url) == [first, second])
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").map(\.url) == [first, second])
    }

    @Test @MainActor func legacyP2PLinksUseManualDispatchOnlyInFullFlavor() throws {
        for link in [
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=release.zip",
            "ed2k://|file|release.zip|1|0123456789abcdef0123456789abcdef|/"
        ] {
            // Exercise wrapped links too: store flavor does not register the raw P2P schemes.
            let capture = try deepLink(link, [URLQueryItem(name: "filename", value: "release.zip")])
            #expect(capture.route("zip=link:desktop") == nil)
            let form = NewDownloadForm(state: HostState(), confirmation: CaptureConfirmation(capture, sessionGeneration: 1))
            #expect(form.entries.map(\.url) == [link])
            // The test target does not inherit the app target's compilation conditions.
            let storeBuild = BuildFlavor.key(full: "full", store: "store") == "store"
            #expect(form.captureBlocksRemote(form.entries) == storeBuild)
            #expect(NewDownloadForm.blocksP2PSubmission(form.entries) == storeBuild)
        }
    }

    @Test @MainActor func wrappedStoreP2PDoesNotBlockQueuedHTTPConfirmation() throws {
        let http = try deepLink("https://host.test/a.zip")
        let magnet = try deepLink("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        let storeBuild = BuildFlavor.key(full: "full", store: "store") == "store"

        var httpFirst = CaptureConfirmation(http, sessionGeneration: 1)
        let appendedMagnet = httpFirst.append(magnet, sessionGeneration: 1)
        #expect(appendedMagnet == !storeBuild)
        var p2pFirst = CaptureConfirmation(magnet, sessionGeneration: 1)
        let appendedHTTP = p2pFirst.append(http, sessionGeneration: 1)
        #expect(appendedHTTP == !storeBuild)

        let form = NewDownloadForm(state: HostState(), confirmation: httpFirst)
        #expect(!NewDownloadForm.blocksP2PSubmission(form.entries))
        #expect(!form.captureBlocksRemote(form.entries))
        #expect(form.dispatchItems().map(\.entry.url) == (storeBuild ? [http.link] : [http.link, magnet.link]))
    }

    @Test func staleRuleEditorCannotReplaceOrDeleteShiftedOrReplacedRows() throws {
        let original = CaptureDeviceRuleList(wire: "opaque\napk=link:one\nexe=link:two\napk=link:one")
        let row = try #require(original.rows.last)
        let replacement = CaptureDeviceRule(suffix: "zip", targetId: "link:three")
        let shifted = CaptureDeviceRuleList(wire: "opaque\nexe=link:two\napk=link:one\napk=link:one")
        let replaced = CaptureDeviceRuleList(wire: "opaque\napk=link:one\nexe=link:two\napk=link:four")

        for changed in [shifted, replaced] {
            #expect(changed.replacing(row, from: original, with: replacement) == nil)
            #expect(changed.replacing(row, from: original, with: nil) == nil)
        }
        #expect(original.replacing(row, from: original, with: replacement) == "opaque\napk=link:one\nexe=link:two\nzip=link:three")
        #expect(original.replacing(row, from: original, with: nil) == "opaque\napk=link:one\nexe=link:two")
    }

    @Test @MainActor func consecutiveWarmOpensShareOneConfirmationBeforePresentation() throws {
        var state = HostState()
        state.connection = .live
        state.sections[HostSection.agentPreferences] = try ProtocolJSON.encode(
            AgentPreferencesDto(values: [CaptureDeviceRule.preferenceKey: .string("zip=link:desktop")]),
            what: "capture preferences"
        )
        let source = try deepLink("https://host.test/first.zip")
        let plan = try #require(source.plan(in: state))
        let first = PendingExternalCapture(sessionGeneration: 3, capture: plan.capture, needsConfirmation: true)
        let before = first.confirmAfter.advanced(by: .milliseconds(-1))
        #expect(first.confirmation(followedBy: [], in: state, now: before, willDispatch: { $0.attemptSilent }) == nil)

        let next = try deepLink("https://host.test/second.zip")
        let queued = [
            PendingExternalCapture(sessionGeneration: 3, capture: next),
            PendingExternalCapture(sessionGeneration: 3, capture: try deepLink("https://host.test/local.pdf"))
        ]
        let confirmation = try #require(first.confirmation(
            followedBy: queued[...], in: state, now: first.confirmAfter, willDispatch: { $0.attemptSilent }
        ))
        let form = NewDownloadForm(state: state, confirmation: confirmation)
        #expect(form.targetId == "link:desktop")
        #expect(form.dispatchItems().map(\.entry.url) == [source.link, next.link])
    }

    @Test @MainActor func sameTargetPrefillDispatchesEachFilenameAndRequiresExplicitTargetForAddedLinks() throws {
        var first = try deepLink("https://host.test/one", [URLQueryItem(name: "filename", value: "one.zip")])
        var second = try deepLink("https://host.test/two", [URLQueryItem(name: "filename", value: "two.zip")])
        first.targetId = "link:desktop"
        second.targetId = "cloud:laptop"
        var group = CaptureConfirmation(first, sessionGeneration: 3)
        let appendedDifferentTarget = group.append(second, sessionGeneration: 3)
        #expect(!appendedDifferentTarget)
        second.targetId = first.targetId
        let appendedSameTarget = group.append(second, sessionGeneration: 3)
        try #require(appendedSameTarget)
        let form = NewDownloadForm(state: HostState(), confirmation: group)
        #expect(form.targetId == "link:desktop")
        #expect(!form.mixesInferredTarget(with: form.entries))
        #expect(!form.captureBlocksRemote(form.entries))
        #expect(form.dispatchItems().map(\.fileName) == ["one.zip", "two.zip"])

        let definitivelyRejected = try #require(form.entries.last)
        form.retain([definitivelyRejected])
        #expect(form.dispatchItems().map(\.fileName) == ["two.zip"])
        form.appendText("https://host.test/manual")
        #expect(form.mixesInferredTarget(with: form.entries))
        form.captureTargetEdited = true
        #expect(!form.mixesInferredTarget(with: form.entries))
    }

    @Test @MainActor func queuedContextStaysWithEachSourceWhenRowsAreReordered() throws {
        let first = try deepLink("https://host.test/one", [
            URLQueryItem(name: "filename", value: "one.zip"),
            URLQueryItem(name: "cookies", value: "sid=first"),
            URLQueryItem(name: "headers", value: #"{"X-Test":"first"}"#)
        ])
        let second = try deepLink("https://other.test/two", [
            URLQueryItem(name: "filename", value: "two.zip"),
            URLQueryItem(name: "referrer", value: "https://other.test/origin"),
            URLQueryItem(name: "headers", value: #"{"X-Test":"second"}"#)
        ])
        let duplicateURL = try deepLink(first.link)
        let explicitDirectory = try deepLink(second.link, [URLQueryItem(name: "dir", value: "/explicit")])
        var group = CaptureConfirmation(first, sessionGeneration: 3)
        let appendedDifferentSession = group.append(second, sessionGeneration: 4)
        #expect(!appendedDifferentSession)
        let appendedDuplicate = group.append(duplicateURL, sessionGeneration: 3)
        #expect(!appendedDuplicate)
        let appendedExplicitDirectory = group.append(explicitDirectory, sessionGeneration: 3)
        #expect(!appendedExplicitDirectory)
        let appendedCompatible = group.append(second, sessionGeneration: 3)
        try #require(appendedCompatible)

        let form = NewDownloadForm(state: HostState(), confirmation: group)
        form.urlText = second.link + "\n" + first.link + "\nhttps://host.test/edited"
        #expect(form.captureBlocksRemote(form.entries))
        let requests = form.buildRequests(startPaused: false, queue: "", manualProxy: "")
        #expect(requests.map(\.url) == [second.link, first.link, "https://host.test/edited"])
        #expect(requests.map(\.fileName) == ["two.zip", "one.zip", ""])
        #expect(requests.map(\.cookies) == ["", "sid=first", ""])
        #expect(requests.map(\.referrer) == ["https://other.test/origin", "", ""])
        #expect(requests.map(\.headers) == [["X-Test": "second"], ["X-Test": "first"], [:]])
    }

    @Test @MainActor func disconnectAfterLostReceiptRetainsOnlyUnsentRows() async {
        let urls = ["https://host.test/in-flight", "https://host.test/second", "https://host.test/third"]
        let entries = urls.map { UrlEntry(url: $0) }
        let target = DispatchTarget(kind: .link, deviceId: "peer", name: "Peer", online: true, defaultSaveDir: nil, pathStyle: nil)
        let agent = AgentAPI(session: UnavailableSession(HostError(.timeout)))
        var connected = true
        let summary = await Dispatcher.run(
            entries.map { DispatchItem(entry: $0, fileName: nil) }, to: target, saveDir: nil, agent: agent,
            preserveUncertainty: true, canSend: { connected }
        ) { _ in
            connected = false
        }
        #expect(summary.uncertain == 1)
        #expect(summary.failedEntries.map(\.url) == Array(urls.dropFirst()))
    }

    private func deepLink(_ url: String, _ metadata: [URLQueryItem] = []) throws -> ExternalCapture {
        var envelope = URLComponents()
        envelope.scheme = "fluxdown"
        envelope.host = "download"
        envelope.queryItems = [URLQueryItem(name: "url", value: url)] + metadata
        return ExternalCapture(try #require(envelope.url))
    }
}
