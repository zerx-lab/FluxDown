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
        #expect(!credential.portable)
        let cookie = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&cookies=sid%3Dsecret")))
        #expect(cookie.cookies == "sid=secret")
        #expect(!cookie.portable)
        let malformed = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&headers=%7Bbroken")))
        #expect(malformed.unsupported)
        #expect(!malformed.portable)
        let post = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&method=POST")))
        #expect(!post.portable)
    }

    @Test func browserFormEncodingPreservesSpacesAndLiteralPlus() throws {
        let capture = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip%3Fq%3Dx%2By&filename=My+file%2Bcopy.zip&cookies=id%3Da%2Bb%3B+token%3D1")))
        #expect(capture.link == "https://host.test/a.zip?q=x+y")
        #expect(capture.fileName == "My file+copy.zip")
        #expect(capture.cookies == "id=a+b; token=1")
    }

    @Test func embeddedProtocolIsPartOfTheCapturedHTTPSource() throws {
        let capture = ExternalCapture(try #require(URL(string: "https://host.test/a.zip?next=magnet:?xt=other")))
        #expect(capture.portable)
        #expect(parseEntries(capture.link).map(\.url) == [capture.link])
    }

    @Test @MainActor func unsupportedEnvelopeCannotBecomeAPlainGetViaTextParsingOrEditing() throws {
        let prefix = "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip"
        for suffix in ["&method=POST", "%0Ahttps%3A%2F%2Fother.test%2Fb.zip"] {
            let capture = ExternalCapture(try #require(URL(string: prefix + suffix)))
            let form = NewDownloadForm(prefill: capture.link, state: HostState(), capture: capture)
            #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").isEmpty)
            form.urlText = "https://host.test/a.zip"
            #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").isEmpty)
        }
    }

    @Test @MainActor func definitiveLinkRejectionIsRetainedButUncertainDeliveryIsNeverOfferedForRetry() {
        let rejected = UrlEntry(url: "https://host.test/rejected.zip")
        let ambiguous = UrlEntry(url: "https://host.test/ambiguous.zip")
        var summary = DispatchSummary()
        for code: HostErrorCode in [.unavailable, .timeout, .cancelled, .internal] {
            summary.recordFailure(HostError(code, retryable: true), entry: ambiguous, preserveUncertainty: true)
        }
        summary.recordFailure(HostError(.conflict), entry: rejected, preserveUncertainty: true)
        #expect(summary.uncertain == 4)
        #expect(summary.failedEntries == [rejected])
        #expect(summary.firstError?.code == .conflict)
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
        let form = NewDownloadForm(prefill: capture.link, state: HostState(), capture: capture)
        form.advanced.userAgent = "custom-agent"
        form.advanced.headers = [HeaderDraft(id: 0, key: "x-old", value: "new")]
        let request = try #require(form.buildRequests(startPaused: true, queue: "main", manualProxy: "").first)
        let base = try #require(ManifestBaseOptions(request: request, categoryMode: form.categoryState.mode))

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
            #expect(ManifestBaseOptions(request: request, categoryMode: .auto) == nil)
        }
    }
    #endif

    @Test func duplicateMetadataCannotSilentlySelectAnotherSource() throws {
        let capture = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&url=https%3A%2F%2Fother.test%2Fb.zip")))
        #expect(capture.link == "https://host.test/a.zip")
        #expect(capture.unsupported)
        #expect(!capture.portable)
    }
}
