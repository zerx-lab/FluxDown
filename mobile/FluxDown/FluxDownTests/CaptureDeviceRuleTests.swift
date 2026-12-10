import FluxDomain
import Foundation
import Testing
@testable import FluxDown

struct CaptureDeviceRuleTests {
    private func parse(_ value: String) throws -> ExternalCapture {
        let url = try #require(URL(string: value))
        return try #require(ExternalCapture.parse(url)?.first)
    }

    @MainActor private func confirmation(_ router: AppRouter) throws -> ExternalDownloadConfirmation {
        guard case let .externalDownload(confirmation)? = router.sheet else {
            throw TestError.missingConfirmation
        }
        return confirmation
    }

    private enum TestError: Error { case missingConfirmation }

    @Test func protocolFormDecodesSpacesAndLiteralPlusesExactlyOnce() throws {
        let capture = try parse("fluxdown://download/?%75rl=https%3A%2F%2Fhost.test%2Fa%2520b%2Bc.zip%3Ftoken%3DA%252BB%26raw%3D%25250A&filename=A+B%2BC.zip&dir=%2Fmy+folder%2B%252F&cookies=sid%3Da%2Bb%3B+pref%3D1&referrer=https%3A%2F%2Forigin.test%2F%3Fq%3D%2520&headers=%7B%22X-Token%22%3A%22one+two%2Bthree%2525%22%7D")
        #expect(capture.link == "https://host.test/a%20b+c.zip?token=A%2BB&raw=%250A")
        #expect(capture.fileName == "A B+C.zip")
        #expect(capture.saveDir == "/my folder+%2F")
        #expect(capture.cookies == "sid=a+b; pref=1")
        #expect(capture.referrer == "https://origin.test/?q=%20")
        #expect(capture.headers == ["X-Token": "one two+three%25"])
    }

    @Test @MainActor func plainMultilineProtocolEnvelopeUsesOneConfirmation() throws {
        let url = try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa%250A.zip%0Ahttps%3A%2F%2Fhost.test%2Fb.zip%0D%0Aftp%3A%2F%2Fhost.test%2Fc.zip"))
        let captures = try #require(ExternalCapture.parse(url))
        let router = AppRouter()
        for capture in captures {
            router.enqueueExternalDownload(capture, sourceHostID: "source")
        }
        #expect(router.presentNextExternalDownload())
        let form = try confirmation(router).makeDraft(state: HostState())
        #expect(form.buildRequests(startPaused: false, queue: "", manualProxy: "").map(\.url) == [
            "https://host.test/a%0A.zip", "https://host.test/b.zip", "ftp://host.test/c.zip",
        ])
        router.sheet = nil
        #expect(!router.presentNextExternalDownload())
    }

    @Test @MainActor func multilineEnvelopeKeepsRequestMetadataOnFirstConfirmation() throws {
        let envelope = "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip%0Ahttps%3A%2F%2Fhost.test%2Fb.zip"
        let url = try #require(URL(string: envelope + "&filename=First+file.zip&dir=%2Fprivate&cookies=sid%3Dfirst&referrer=https%3A%2F%2Forigin.test%2F"))
        let captures = try #require(ExternalCapture.parse(url))
        let router = AppRouter()
        for capture in captures {
            router.enqueueExternalDownload(capture, sourceHostID: "source")
        }
        #expect(router.presentNextExternalDownload())
        let first = try confirmation(router).makeDraft(state: HostState())
        let firstRequests = first.buildRequests(startPaused: false, queue: "", manualProxy: "")
        #expect(firstRequests.map(\.url) == ["https://host.test/a.zip"])
        let request = try #require(firstRequests.first)
        #expect(request.fileName == "First file.zip")
        #expect(request.saveDir == "/private")
        #expect(request.cookies == "sid=first")
        #expect(request.referrer == "https://origin.test/")

        router.sheet = nil
        #expect(router.presentNextExternalDownload())
        let plain = try confirmation(router).makeDraft(state: HostState())
        let plainRequests = plain.buildRequests(startPaused: false, queue: "", manualProxy: "")
        #expect(plainRequests.map(\.url) == ["https://host.test/b.zip"])
        let next = try #require(plainRequests.first)
        #expect(next.saveDir.isEmpty && next.cookies.isEmpty && next.fileName.isEmpty && next.referrer.isEmpty)

        for field in ["method=POST", "body=data", "headers=%7Bbroken", "filename=a&filename=b"] {
            let malformed = try #require(URL(string: envelope + "&" + field))
            #expect(ExternalCapture.parse(malformed) == nil)
        }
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

    @Test func ruleValidationReportsTheFirstBadLineAndMatchesTheSameGrammar() throws {
        let capture = try parse("https://host.test/a.zip")
        let valid = "\r\n .ZiP = cloud:device-1\r\n"
        #expect(ExternalCapture.invalidRuleLine(in: valid) == nil)
        #expect(capture.route(valid) == "cloud:device-1")
        for line in ["..zip=link:peer", "zïp=link:peer", "zip=http:peer", "zip=link:", "zip=link:a:b",
                     "zip=link:a=b", "zip=link:a b", "zip=link:a\u{7F}b"] {
            let wire = "\r\n \r\n" + line + "\r\nzip=link:valid"
            #expect(ExternalCapture.invalidRuleLine(in: wire) == 3)
            #expect(capture.route(wire) == "link:valid")
        }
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
                                   captures: [capture.confirmationPayload(ruleMatched: rule != nil)])

        #expect(!form.captureUnreadableContext)
        let request = try #require(form.buildRequests(startPaused: false, queue: "", manualProxy: "").first)
        #expect(request.url == "https://host.test/a.zip")

        let matched = capture.route("zip=link:desktop")
        #expect(matched == "link:desktop")
        let protected = capture.confirmationPayload(ruleMatched: matched != nil)
        let matchedForm = NewDownloadForm(prefill: protected.link, state: HostState(), captures: [protected])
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
            let form = NewDownloadForm(prefill: payload.link, state: HostState(), captures: [payload])
            form.chooseTarget(target.id)
            #expect(form.target(in: [target]) == target)
            #expect(!form.blocksRemoteDispatch)
            #expect(form.dispatchItems().map(\.entry.url) == [capture.link])
            form.advanced.referrer = "https://origin.test/"
            #expect(form.blocksRemoteDispatch)

            capture.cookies = "sid=secret"
            let contextual = NewDownloadForm(prefill: capture.link, state: HostState(),
                                             captures: [capture.confirmationPayload(ruleMatched: false)])
            contextual.chooseTarget(target.id)
            #expect(contextual.blocksRemoteDispatch)
        }

        let extra = try parse("fluxdown://download?url=magnet%3A%3Fxt%3Durn%3Abtih%3Aabc&context=unrecognized")
        let form = NewDownloadForm(prefill: extra.link, state: HostState(),
                                   captures: [extra.confirmationPayload(ruleMatched: false)])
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
            #expect(ExternalCapture.parse(url) == nil)
        }
        for field in ["action=remove", "method=POST", "body=data", "audioUrl=https://host.test/audio"] {
            let capture = try parse("fluxdown://download?\(link)&\(field)")
            let confirmation = capture.confirmationPayload(ruleMatched: false)
            let form = NewDownloadForm(prefill: capture.link, state: HostState(), captures: [confirmation])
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
        let form = NewDownloadForm(prefill: capture.link, state: HostState(), captures: [confirmation])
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
            let form = NewDownloadForm(prefill: capture.link, state: HostState(), captures: [capture])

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
        let form = NewDownloadForm(prefill: capture.link, state: HostState(), captures: [capture])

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

    @Test @MainActor func manuallyChosenUnruledCaptureTargetFallsBackWhenItDisappears() throws {
        var capture = try parse("https://host.test/file.zip")
        let target = DispatchTarget(kind: .link, deviceId: "desktop", name: "Desktop",
                                    online: true, defaultSaveDir: nil, pathStyle: nil)
        let form = NewDownloadForm(prefill: capture.link, state: HostState(), captures: [capture])
        form.chooseTarget(target.id)
        #expect(form.target(in: [target]) == target)
        #expect(form.target(in: []) == nil)
        #expect(!form.requiresCaptureDestination)

        capture.requiresTargetChoice = true
        let unresolved = NewDownloadForm(prefill: capture.link, state: HostState(), captures: [capture])
        #expect(unresolved.requiresCaptureDestination)
        unresolved.chooseTarget(target.id)
        #expect(unresolved.target(in: []) == nil)
        #expect(unresolved.requiresCaptureDestination)
        unresolved.chooseTarget(nil)
        #expect(!unresolved.requiresCaptureDestination)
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
                let form = NewDownloadForm(prefill: capture.link, state: HostState(), captures: [capture])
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
                                       state: HostState(), captures: [capture])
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

        router.enqueueExternalDownload(first, sourceHostID: "source-a", isRetry: true)
        router.enqueueExternalDownload(second, sourceHostID: "source-b", isRetry: true)
        #expect(!router.presentNextExternalDownload())
        #expect(router.sheet == draft)

        for (capture, source) in [(first, "source-a"), (second, "source-b")] {
            router.sheet = nil
            #expect(router.presentNextExternalDownload())
            let item = try confirmation(router)
            #expect(item.makeDraft(state: HostState()).entries.map(\.url) == [capture.link])
            #expect(item.sourceHostID == source)
        }
    }

    @Test @MainActor func activeGroupingPreservesEditsAndGroupsTheNextQueuedLinks() throws {
        let first = try parse("https://host.test/first.zip")
        let second = try parse("https://host.test/second.zip")
        let third = try parse("https://host.test/third.zip")
        let fourth = try parse("https://host.test/fourth.zip")
        let router = AppRouter()
        router.enqueueExternalDownload(first, sourceHostID: "source")
        #expect(router.presentNextExternalDownload())
        let active = try confirmation(router)
        let form = active.makeDraft(state: HostState())

        router.enqueueExternalDownload(second, sourceHostID: "source")
        #expect(form.entries.map(\.url) == [first.link, second.link])
        let edited = form.urlText + "\n  out=manual.zip\n"
        form.urlText = edited
        router.enqueueExternalDownload(third, sourceHostID: "source")
        router.enqueueExternalDownload(fourth, sourceHostID: "source")
        #expect(form.urlText == edited)

        router.sheet = nil
        #expect(router.presentNextExternalDownload())
        let next = try confirmation(router).makeDraft(state: HostState())
        #expect(next.entries.map(\.url) == [third.link, fourth.link])
        #expect(next.entries.allSatisfy { $0.fileName.isEmpty })
        router.sheet = nil
        #expect(!router.presentNextExternalDownload())
    }

    @Test @MainActor func groupingDoesNotCrossAnInFlightDraftOrQueueBoundary() throws {
        let first = try parse("https://host.test/first.zip")
        let second = try parse("https://host.test/second.zip")
        let third = try parse("https://host.test/third.zip")
        let fourth = try parse("https://host.test/fourth.zip")
        let router = AppRouter()
        router.enqueueExternalDownload(first, sourceHostID: "source")
        #expect(router.presentNextExternalDownload())
        let form = try confirmation(router).makeDraft(state: HostState())
        form.submitting = true
        router.enqueueExternalDownload(second, sourceHostID: "source")
        form.submitting = false
        router.enqueueExternalDownload(third, sourceHostID: "different-source")
        router.enqueueExternalDownload(fourth, sourceHostID: "source", isRetry: true)
        router.enqueueExternalDownload(first, sourceHostID: "source")
        #expect(form.entries.map(\.url) == [first.link])

        for (capture, source) in [(second, "source"), (third, "different-source"), (fourth, "source"), (first, "source")] {
            router.sheet = nil
            #expect(router.presentNextExternalDownload())
            let next = try confirmation(router)
            #expect(next.sourceHostID == source)
            #expect(next.makeDraft(state: HostState()).entries.map(\.url) == [capture.link])
        }
        router.sheet = nil
        #expect(!router.presentNextExternalDownload())
    }

    @Test(arguments: [false, true])
    @MainActor func repeatedCaptureGetsItsOwnConfirmation(active: Bool) throws {
        let first = try parse("https://host.test/first.zip")
        let second = try parse("https://host.test/second.zip")
        let third = try parse("https://host.test/third.zip")
        let router = AppRouter()
        router.enqueueExternalDownload(first, sourceHostID: "source")
        if active {
            #expect(router.presentNextExternalDownload())
            _ = try confirmation(router).makeDraft(state: HostState())
        }

        for capture in [second, first, third] {
            router.enqueueExternalDownload(capture, sourceHostID: "source")
        }

        if !active { #expect(router.presentNextExternalDownload()) }
        let original = try confirmation(router)
        #expect(original.makeDraft(state: HostState()).entries.map(\.url) == [first.link, second.link])
        router.sheet = nil
        #expect(router.presentNextExternalDownload())
        let repeated = try confirmation(router)
        #expect(repeated.id != original.id)
        #expect(repeated.makeDraft(state: HostState()).entries.map(\.url) == [first.link, third.link])
        router.sheet = nil
        #expect(!router.presentNextExternalDownload())
    }

    @Test @MainActor func groupedRuleConfirmationsCannotRouteAnUncapturedRow() throws {
        let firstTarget = DispatchTarget(kind: .link, deviceId: "first", name: "First",
                                         online: true, defaultSaveDir: nil, pathStyle: nil)
        let secondTarget = DispatchTarget(kind: .link, deviceId: "second", name: "Second",
                                          online: true, defaultSaveDir: nil, pathStyle: nil)
        let router = AppRouter()
        for (name, target) in [("a", firstTarget), ("b", firstTarget), ("c", secondTarget), ("d", firstTarget)] {
            var capture = try parse("https://host.test/\(name).zip")
            capture.applyRule(target.id, target: target)
            router.enqueueExternalDownload(capture, sourceHostID: "source")
        }
        #expect(router.presentNextExternalDownload())
        let grouped = try confirmation(router).makeDraft(state: HostState())
        #expect(grouped.target(in: [firstTarget, secondTarget]) == firstTarget)
        #expect(grouped.dispatchItems().map(\.entry.url) == ["https://host.test/a.zip", "https://host.test/b.zip"])
        #expect(!grouped.hasUnroutedEntries(grouped.entries))
        grouped.appendText("https://host.test/manual.zip")
        #expect(grouped.hasUnroutedEntries(grouped.entries))
        grouped.chooseTarget(firstTarget.id)
        #expect(!grouped.hasUnroutedEntries(grouped.entries))

        for (name, target) in [("c", secondTarget), ("d", firstTarget)] {
            router.sheet = nil
            #expect(router.presentNextExternalDownload())
            let next = try confirmation(router).makeDraft(state: HostState())
            #expect(next.target(in: [firstTarget, secondTarget]) == target)
            #expect(next.entries.map(\.url) == ["https://host.test/\(name).zip"])
        }
    }
}
