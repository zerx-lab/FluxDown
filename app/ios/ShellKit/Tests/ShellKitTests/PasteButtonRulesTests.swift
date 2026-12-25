import Testing

@testable import ShellKit

struct PasteButtonRulesTests {
    @Test(arguments: [
        ("#0969da", [0x09, 0x69, 0xDA, 0xFF]), ("#0969DA80", [0x09, 0x69, 0xDA, 0x80]),
        ("#1af", [0x11, 0xAA, 0xFF, 0xFF]), ("#1af8", [0x11, 0xAA, 0xFF, 0x88]),
    ] as [(String, [UInt8])])
    func cssColorsAreRead(text: String, expected: [UInt8]) throws {
        let color = try #require(CSSColor(text))
        #expect([color.red, color.green, color.blue, color.alpha] == expected)
    }

    @Test(arguments: ["", "#", "0969da", "#0969d", "#0969dg", "#０969da", "red"])
    func otherColorsAreNot(text: String) {
        #expect(CSSColor(text) == nil)
    }

    @Test func propsApplyInAnyOrderAndCanBeRemoved() {
        var first = PasteButtonStyle()
        first.set("background", "#fff")
        first.set("radius", .int(12))
        var second = PasteButtonStyle()
        second.set("radius", .double(12))
        second.set("background", "#ffffff")
        #expect(first == second && first != PasteButtonStyle())

        first.set("background", .null)
        first.set("radius", .int(-1))
        first.set("unknown", "#000")
        #expect(first == PasteButtonStyle())
    }

    @Test func displayFallsBackToFull() {
        var style = PasteButtonStyle()
        #expect(style.display == .full)
        style.set("display", "icon")
        #expect(style.display == .icon)
        style.set("display", "label")
        #expect(style.display == .full)
        style.set("display", "icon")
        style.set("display", .null)
        #expect(style.display == .full)
    }

    @Test func itemsBecomeLinesWithTextFirst() {
        let items = [
            PastedItem(text: "https://a/1", link: "https://a/1"),
            PastedItem(text: " \n", link: "https://a/2"),
            PastedItem(text: nil, link: nil),
            PastedItem(text: "magnet:?xt=1\nmagnet:?xt=2", link: nil),
        ]
        #expect(PastedItem.joined(items) == "https://a/1\nhttps://a/2\nmagnet:?xt=1\nmagnet:?xt=2")
    }

    @Test func nothingUsableIsNil() {
        #expect(PastedItem.joined([]) == nil)
        #expect(PastedItem.joined([PastedItem(text: "", link: nil), PastedItem(text: nil, link: nil)]) == nil)
    }
}
