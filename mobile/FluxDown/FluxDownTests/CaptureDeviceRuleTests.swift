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

    @Test func duplicateMetadataCannotSilentlySelectAnotherSource() throws {
        let capture = ExternalCapture(try #require(URL(string: "fluxdown://download?url=https%3A%2F%2Fhost.test%2Fa.zip&url=https%3A%2F%2Fother.test%2Fb.zip")))
        #expect(capture.link == "https://host.test/a.zip")
        #expect(capture.unsupported)
        #expect(!capture.portable)
    }
}
