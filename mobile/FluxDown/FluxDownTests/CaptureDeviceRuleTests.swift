import FluxDomain
import Foundation
import Testing
@testable import FluxDown

struct CaptureDeviceRuleTests {
    private func parse(_ value: String) throws -> ExternalCapture {
        let url = try #require(URL(string: value))
        return try #require(ExternalCapture(url))
    }

    @Test func orderedSuffixRulesUseTheCapturedFilenameBeforeTheDecodedURL() throws {
        var capture = try parse("https://host.test/install%2EAPK?next=tool.exe")
        let rules = "..apk=link:invalid\n.APK=cloud:first\napk=cloud:second\nexe=link:desktop"
        #expect(capture.route(rules) == "cloud:first")
        capture.fileName = "tool.EXE"
        #expect(capture.route(rules) == "link:desktop")
        capture.fileName = "no-suffix"
        #expect(capture.route(rules) == nil)
        capture.saveDir = "/local"
        #expect(capture.route(rules) == nil)
    }

    @Test func credentialsAndUnreadableEnvelopeFieldsAreNotPortable() throws {
        let credential = try parse("https://user:secret@host.test/a.zip")
        #expect(!credential.portable)
        let cookie = try parse("fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&cookies=sid%3Dsecret")
        #expect(cookie.cookies == "sid=secret")
        #expect(!cookie.portable)
        let malformed = try parse("fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&headers=%7Bbroken")
        #expect(malformed.unsupported)
        #expect(!malformed.portable)
        let post = try parse("fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&method=POST")
        #expect(!post.portable)
    }

    @Test func duplicateMetadataCannotSilentlySelectAnotherSource() throws {
        let capture = try parse("fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&url=https%3A%2F%2Fother.test%2Fb.zip")
        #expect(capture.link == "https://host.test/a.zip")
        #expect(capture.unsupported)
        #expect(!capture.portable)
    }

    @Test @MainActor func benignExtraFieldsKeepTheLegacyNoRuleFormUsable() throws {
        let capture = try parse("fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&source=browser&source=extension&mimeType=application%2Fzip")
        let rule = capture.route("apk=link:desktop")
        let form = NewDownloadForm(prefill: capture.link, state: HostState(),
                                   capture: capture.confirmationPayload(ruleMatched: rule != nil))

        #expect(!form.captureUnreadableContext)
        let request = try #require(form.buildRequests(startPaused: false, queue: "", manualProxy: "").first)
        #expect(request.url == "https://host.test/a.zip")

        let matched = capture.route("zip=link:desktop")
        #expect(matched == "link:desktop")
        let protected = capture.confirmationPayload(ruleMatched: matched != nil)
        let matchedForm = NewDownloadForm(prefill: protected.link, state: HostState(), capture: protected)
        #expect(!capture.portable)
        #expect(matchedForm.captureUnreadableContext)
        #expect(matchedForm.blocksRemoteDispatch)
    }

    @Test @MainActor func unmatchedFTPAndHashLinksCanBeSentManuallyOnlyWithoutRequestContext() throws {
        let target = DispatchTarget(kind: .link, deviceId: "desktop", name: "Desktop",
                                    online: true, defaultSaveDir: nil, pathStyle: nil)
        for url in [
            "ftp://host.test/a.zip",
            "fluxdown://download?url=ftp%3A%2F%2Fhost.test%2Fa.zip",
            "magnet:?xt=urn:btih:abc",
            "ed2k://%7Cfile%7Ca.zip%7C1%7Ch%7C/",
            "fluxdown://download?url=ed2k%3A%2F%2F%7Cfile%7Ca.zip%7C1%7Ch%7C%2F",
        ] {
            var capture = try parse(url)
            let rule = capture.route("zip=link:desktop")
            #expect(rule == nil)
            #expect(capture.automaticTarget(target, silent: true) == nil)
            let payload = capture.confirmationPayload(ruleMatched: false)
            let form = NewDownloadForm(prefill: payload.link, state: HostState(), capture: payload)
            form.chooseTarget(target.id)
            #expect(form.target(in: [target]) == target)
            #expect(!form.blocksRemoteDispatch)
            #expect(form.dispatchItems().map(\.entry.url) == [capture.link])
            form.advanced.referrer = "https://origin.test/"
            #expect(form.blocksRemoteDispatch)

            capture.cookies = "sid=secret"
            let contextual = NewDownloadForm(prefill: capture.link, state: HostState(),
                                             capture: capture.confirmationPayload(ruleMatched: false))
            contextual.chooseTarget(target.id)
            #expect(contextual.blocksRemoteDispatch)
        }

        let extra = try parse("fluxdown://download?url=magnet%3A%3Fxt%3Durn%3Abtih%3Aabc&context=unrecognized")
        let form = NewDownloadForm(prefill: extra.link, state: HostState(),
                                   capture: extra.confirmationPayload(ruleMatched: false))
        form.chooseTarget(target.id)
        #expect(!form.captureUnreadableContext)
        #expect(form.blocksRemoteDispatch)
    }

    @Test func FTPWithCredentialsCannotDispatchManually() throws {
        let capture = try parse("ftp://user:secret@host.test/a.zip")
        #expect(!capture.confirmationPayload(ruleMatched: false).canDispatchManually)
    }

    @Test @MainActor func unsupportedActionsAreNotTreatedAsBenignNoRuleMetadata() throws {
        let link = "url=https%3A%2F%2Fhost.test%2Fa.zip"
        for envelope in ["fluxdown://open?\(link)", "fluxdown://download/remove?\(link)"] {
            let url = try #require(URL(string: envelope))
            #expect(ExternalCapture(url) == nil)
        }
        for field in ["action=remove", "method=POST", "body=data", "audioUrl=https://host.test/audio"] {
            let capture = try parse("fluxdown://download?\(link)&\(field)")
            let confirmation = capture.confirmationPayload(ruleMatched: false)
            let form = NewDownloadForm(prefill: capture.link, state: HostState(), capture: confirmation)
            #expect(form.captureUnreadableContext)
            #expect(form.blocksRemoteDispatch)
        }
    }

    @Test @MainActor func matchedConfirmationRetainsContextForJustTheCapturedLink() throws {
        let capture = try parse("fluxdown://download?url=https%3A%2F%2Fhost.test%2Ffile&filename=capture.zip&cookies=sid%3Dsecret&referrer=https%3A%2F%2Forigin.test%2F&headers=%7B%22X-Token%22%3A%22secret%22%7D")
        let rule = capture.route("zip=link:desktop")
        #expect(rule == "link:desktop")
        #expect(!capture.portable)
        let confirmation = capture.confirmationPayload(ruleMatched: rule != nil)
        let form = NewDownloadForm(prefill: capture.link, state: HostState(), capture: confirmation)
        #expect(!form.captureUnreadableContext)
        #expect(form.blocksRemoteDispatch)
        form.appendText("https://host.test/another.zip")
        let requests = form.buildRequests(startPaused: false, queue: "", manualProxy: "")
        #expect(requests.map(\.fileName) == ["capture.zip", ""])
        #expect(requests.map(\.cookies) == ["sid=secret", ""])
        #expect(requests.map(\.referrer) == ["https://origin.test/", ""])
        #expect(requests.map(\.headers) == [["X-Token": "secret"], [:]])
    }

    @Test @MainActor func capturedHTTPQueryDoesNotBecomeANestedDownloadLink() throws {
        for nested in ["magnet:?xt=urn:btih:abc", "ed2k://nested.test/file"] {
            let link = "https://host.test/file.zip?next=\(nested)&token=a%2Bb"
            var capture = try parse(link)
            capture.cookies = "sid=secret"
            capture.referrer = "https://origin.test/"
            capture.headers = ["X-Token": "secret"]
            let rule = try #require(capture.route("zip=link:desktop"))
            capture.applyRule(rule, target: nil)
            let form = NewDownloadForm(prefill: capture.link, state: HostState(), capture: capture)

            #expect(form.entries.map(\.url) == [link])
            #expect(form.requiresCaptureDestination)
            #expect(form.blocksRemoteDispatch)
            form.chooseTarget(nil)
            #expect(!form.requiresCaptureDestination)
            let request = try #require(form.buildRequests(startPaused: false, queue: "", manualProxy: "").first)
            #expect(request.url == link)
            #expect(request.cookies == capture.cookies)
            #expect(request.referrer == capture.referrer)
            #expect(request.headers == capture.headers)
        }
    }

    @Test @MainActor func unavailableRuleTargetRequiresAnExplicitChoiceEvenIfItReappears() throws {
        var capture = try parse("https://host.test/file.zip")
        let rule = capture.route("zip=link:desktop")
        capture.applyRule(rule, target: nil)
        let target = DispatchTarget(kind: .link, deviceId: "desktop", name: "Desktop",
                                    online: true, defaultSaveDir: nil, pathStyle: nil)
        let form = NewDownloadForm(prefill: capture.link, state: HostState(), capture: capture)

        #expect(form.targetId == target.id)
        #expect(form.inferredCaptureTarget)
        #expect(form.target(in: [target]) == nil)
        form.chooseTarget(target.id)
        #expect(form.target(in: [target]) == target)
        #expect(form.target(in: []) == nil)
        #expect(form.requiresCaptureDestination)
        form.chooseTarget(nil)
        #expect(!form.inferredCaptureTarget)
        #expect(form.target(in: [target]) == nil)
    }

    @Test func captureDuringStartupWaitsForItsOwnHostSnapshot() throws {
        let capture = try parse("https://host.test/file.zip")
        var state = HostState()
        guard case .waiting = CaptureRoutingSource(sourceHostID: "source", currentHostID: "source", state: state) else {
            Issue.record("Capture was ready before the source snapshot")
            return
        }
        state.connection = .live
        state.info = HostInfo(serviceName: "source", serviceVersion: "1", protocolVersion: 1, capabilities: [])
        guard case .unavailable = CaptureRoutingSource(sourceHostID: "source", currentHostID: "other", state: state) else {
            Issue.record("Capture accepted a replacement host's snapshot")
            return
        }
        let preferences = AgentPreferencesDto(revision: 1, values: [ExternalCapture.preferenceKey: .string("zip=link:desktop")])
        state.sections[HostSection.agentPreferences] = try ProtocolJSON.makeEncoder().encode(preferences)
        guard case let .snapshot(sourceState) = CaptureRoutingSource(sourceHostID: "source", currentHostID: "source", state: state) else {
            Issue.record("Capture did not use the source snapshot")
            return
        }
        #expect(capture.route(sourceState.preferences.string(ExternalCapture.preferenceKey, default: "")) == "link:desktop")
    }

    @Test func silentDispatchDoesNotUseUnknownPresenceOrAnOfflineDirectPeer() throws {
        let capture = try parse("https://host.test/file.zip")
        for kind in [DispatchTarget.Kind.cloud, .link] {
            var target = DispatchTarget(kind: kind, deviceId: "desktop", name: "Desktop",
                                        online: nil, defaultSaveDir: nil, pathStyle: nil)
            #expect(capture.automaticTarget(target, silent: true) == nil)
            target.online = false
            #expect(capture.automaticTarget(target, silent: true) == (kind == .cloud ? target : nil))
            target.online = true
            #expect(capture.automaticTarget(target, silent: true) == target)
        }
    }

    @Test @MainActor func inferredPairedDeviceUsesTheRuleTransportInSilentAndConfirmation() throws {
        for linkOnline in [false, true] {
            let targets = DeviceRules.dispatchTargets(
                cloud: [CloudDevice(deviceId: "desktop", name: "Desktop", platform: nil,
                                    isOnline: !linkOnline, isCurrent: false, appVersion: nil)],
                link: [LinkDevice(fingerprint: "peer", name: "Desktop", platform: nil,
                                  online: linkOnline, cloudDeviceId: "desktop")],
                cloudPresenceKnown: true,
                localReady: true
            )
            for id in ["link:peer", "cloud:desktop"] {
                var capture = try parse("https://host.test/file.zip")
                let target = try #require(DeviceRules.resolveCaptureTarget(id: id, in: targets))
                let usesLink = id.hasPrefix("link:")
                #expect(target.dispatchFingerprint == (usesLink ? "peer" : nil))
                #expect(target.online == (usesLink ? linkOnline : !linkOnline))
                #expect(capture.automaticTarget(target, silent: true) == (!usesLink || linkOnline ? target : nil))

                capture.applyRule(id, target: target)
                let form = NewDownloadForm(prefill: capture.link, state: HostState(), capture: capture)
                #expect(form.target(in: targets) == target)
                form.chooseTarget(id)
                let manual = try #require(form.target(in: targets))
                #expect(manual.id == "cloud:desktop")
                #expect(manual.dispatchFingerprint == (linkOnline ? "peer" : nil))
            }
        }
    }

    @Test @MainActor func unsentCaptureRowsKeepTheAttemptedTransportUntilAnExplicitSelection() throws {
        let capture = try parse("https://host.test/captured.zip")
        let retryURL = "https://host.test/retry.zip"
        func pickerTarget(linkOnline: Bool) -> DispatchTarget {
            DispatchTarget(kind: .cloud, deviceId: "desktop", name: "Desktop", online: true,
                           defaultSaveDir: nil, pathStyle: nil, linkFingerprint: "peer", linkOnline: linkOnline)
        }

        for linkOnline in [false, true] {
            let initial = pickerTarget(linkOnline: linkOnline)
            let changed = pickerTarget(linkOnline: !linkOnline)
            let form = NewDownloadForm(prefill: "\(capture.link)\n\(retryURL)\n  out=retry-name.zip",
                                       state: HostState(), capture: capture)
            form.chooseTarget(initial.id)
            let attempted = try #require(form.target(in: [initial]))
            let failedEntry = try #require(form.entries.last)
            #expect(attempted.dispatchFingerprint == (linkOnline ? "peer" : nil))

            form.retainAfterDispatch([failedEntry], to: attempted)

            #expect(form.entries.map(\.url) == [retryURL])
            #expect(form.dispatchItems().first?.fileName == "retry-name.zip")
            let retry = try #require(form.target(in: [changed]))
            #expect(retry.id == (linkOnline ? "link:peer" : initial.id))
            #expect(retry.dispatchFingerprint == attempted.dispatchFingerprint)
            #expect(form.target(in: []) == nil)
            #expect(form.requiresCaptureDestination)
            if linkOnline {
                var cloudOnly = changed
                cloudOnly.linkFingerprint = nil
                cloudOnly.linkOnline = nil
                #expect(form.target(in: [cloudOnly]) == nil)
            }

            form.chooseTarget(changed.id)
            #expect(form.target(in: [changed])?.dispatchFingerprint == (!linkOnline ? "peer" : nil))
            form.chooseTarget(nil)
            #expect(form.target(in: [changed]) == nil)
            #expect(!form.requiresCaptureDestination)
        }
    }

    @Test @MainActor func failedConfirmationsWaitBehindDraftAndKeepSourceOrder() throws {
        let first = try parse("https://host.test/first.zip")
        let second = try parse("https://host.test/second.zip")
        let router = AppRouter()
        router.openNewDownload(prefill: "https://host.test/open.zip")
        let draft = router.sheet

        router.enqueueExternalDownload(first, sourceHostID: "source-a")
        router.enqueueExternalDownload(second, sourceHostID: "source-b")
        #expect(!router.presentNextExternalDownload())
        #expect(router.sheet == draft)

        for (capture, source) in [(first, "source-a"), (second, "source-b")] {
            router.sheet = nil
            #expect(router.presentNextExternalDownload())
            guard case let .externalDownload(received, sourceHostID, _)? = router.sheet else {
                Issue.record("Expected a queued confirmation")
                return
            }
            #expect(received == capture)
            #expect(sourceHostID == source)
        }
    }
}
