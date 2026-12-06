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
        let protected = try #require(capture.confirmationPayload(ruleMatched: matched != nil))
        let matchedForm = NewDownloadForm(prefill: protected.link, state: HostState(), capture: protected)
        #expect(!capture.portable)
        #expect(matchedForm.captureUnreadableContext)
        #expect(matchedForm.captureBlocksRemote)
    }

    @Test @MainActor func unsupportedActionsAreNotTreatedAsBenignNoRuleMetadata() throws {
        let link = "url=https%3A%2F%2Fhost.test%2Fa.zip"
        for envelope in ["fluxdown://open?\(link)", "fluxdown://download/remove?\(link)"] {
            let url = try #require(URL(string: envelope))
            #expect(ExternalCapture(url) == nil)
        }
        for field in ["action=remove", "method=POST", "body=data", "audioUrl=https://host.test/audio"] {
            let capture = try parse("fluxdown://download?\(link)&\(field)")
            let confirmation = try #require(capture.confirmationPayload(ruleMatched: false))
            let form = NewDownloadForm(prefill: capture.link, state: HostState(), capture: confirmation)
            #expect(form.captureUnreadableContext)
            #expect(form.captureBlocksRemote)
        }
    }

    @Test @MainActor func matchedConfirmationRetainsContextForJustTheCapturedLink() throws {
        let capture = try parse("fluxdown://download?url=https%3A%2F%2Fhost.test%2Ffile&filename=capture.zip&cookies=sid%3Dsecret&referrer=https%3A%2F%2Forigin.test%2F&headers=%7B%22X-Token%22%3A%22secret%22%7D")
        let rule = capture.route("zip=link:desktop")
        #expect(rule == "link:desktop")
        #expect(!capture.portable)
        let confirmation = try #require(capture.confirmationPayload(ruleMatched: rule != nil))
        let form = NewDownloadForm(prefill: capture.link, state: HostState(), capture: confirmation)
        #expect(!form.captureUnreadableContext)
        #expect(form.captureBlocksRemote)
        form.appendText("https://host.test/another.zip")
        let requests = form.buildRequests(startPaused: false, queue: "", manualProxy: "")
        #expect(requests.map(\.fileName) == ["capture.zip", ""])
        #expect(requests.map(\.cookies) == ["sid=secret", ""])
        #expect(requests.map(\.referrer) == ["https://origin.test/", ""])
        #expect(requests.map(\.headers) == [["X-Token": "secret"], [:]])
    }
}
