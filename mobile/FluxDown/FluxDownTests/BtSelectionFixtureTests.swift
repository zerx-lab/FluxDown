#if FULL_FLAVOR
import FluxDomain
import Foundation
import Testing

@testable import FluxDown

private final class BtSelectionFixtureBundle: NSObject {}

private struct BtSelectionFixture: Decodable {
    struct File: Decodable {
        var index: Int32
        var path: String
        var size: Int64
    }

    struct Case: Decodable {
        struct Sort: Decodable {
            var column: String
            var direction: String
        }

        var name: String
        var query: String?
        var category: String?
        var fileExtension: String?
        var sort: Sort?
        var collapsed: [String]?
        var selected: [Int32]
        var expectedMatching: [Int32]
        var expectedVisible: [Int32]
        var expectedCount: Int
        var expectedSize: Int64

        enum CodingKeys: String, CodingKey {
            case name, query, category, sort, collapsed, selected
            case fileExtension = "extension"
            case expectedMatching, expectedVisible, expectedCount, expectedSize
        }
    }

    var files: [File]
    var cases: [Case]
}

struct BtSelectionFixtureTests {
    @MainActor
    @Test func remoteTorrentKeepsAnUnchangedRelativeDestination() {
        let unchanged = btSelectionDestination(initial: "relative/downloads", input: " relative/downloads ", isLocalHost: false)
        #expect(unchanged.isValid)
        #expect(unchanged.saveDirOverride == nil)

        let changedRelative = btSelectionDestination(initial: "relative/downloads", input: "other/downloads", isLocalHost: false)
        #expect(!changedRelative.isValid)
        #expect(changedRelative.saveDirOverride == nil)

        let changedWindows = btSelectionDestination(initial: "relative/downloads", input: "  C:\\Downloads  ", isLocalHost: false)
        #expect(changedWindows.isValid)
        #expect(changedWindows.saveDirOverride == "C:\\Downloads")
    }

    @MainActor
    @Test func clearOrEmbeddedTorrentDestinationDoesNotOverrideTheHost() {
        let cleared = btSelectionDestination(initial: "/downloads", input: "  ", isLocalHost: false)
        #expect(cleared.isValid)
        #expect(cleared.saveDirOverride == nil)

        let local = btSelectionDestination(initial: "/downloads", input: "/outside/Documents", isLocalHost: true)
        #expect(local.isValid)
        #expect(local.saveDirOverride == nil)
    }

    @Test func selectionMatchesSharedDesktopWebMobileCases() throws {
        let url = try #require(Bundle(for: BtSelectionFixtureBundle.self).url(forResource: "bt_selection_cases", withExtension: "json"))
        let fixture = try JSONDecoder().decode(BtSelectionFixture.self, from: Data(contentsOf: url))
        let files = fixture.files.map { BtFile(index: $0.index, path: $0.path, size: $0.size) }
        let tree = buildBtTree(files)
        let subtitle = TaskCategory(id: "builtin_subtitle", name: "Subtitles", icon: "fileText", extensions: ["srt", "ass"], position: 8)
        let categoryIndex = CategoryIndex(TaskCategory.builtin + [subtitle])
        let categories = Dictionary(uniqueKeysWithValues: files.map { file in
            (file.index, categoryIndex.categoryOfFileName(String(btFileName(file.path)))?.id ?? "builtin_other")
        })
        for item in fixture.cases {
            let category = item.category ?? "all"
            let filter = BtSelectionFilter(
                query: item.query ?? "",
                categoryIDs: category == "all" ? [] : ["builtin_\(category)"],
                fileExtension: item.fileExtension ?? ""
            )
            let matching = filter.isActive ? filter.matchingFiles(files, categoryByIndex: categories) : files
            var sort = BtSelectionSort()
            if let requested = item.sort {
                sort.column = try #require(BtSelectionSortColumn(rawValue: requested.column))
                sort.direction = try #require(BtSelectionSortDirection(rawValue: requested.direction))
            }
            let visibleTree = filter.isActive ? buildBtTree(matching) : tree
            let collapsed = filter.isActive ? [] : Set(item.collapsed ?? [])
            let rows = flattenBtTree(visibleTree, collapsed: collapsed, sort: sort)
            let visible = rows.compactMap { node -> Int32? in
                if case let .file(_, _, file) = node { return file.index }
                return nil
            }
            let summary = btSelectionSummary(files: files, selected: Set(item.selected))
            #expect(matching.map(\.index) == item.expectedMatching, "\(item.name)")
            #expect(visible == item.expectedVisible, "\(item.name)")
            #expect(summary.count == item.expectedCount, "\(item.name)")
            #expect(summary.size == item.expectedSize, "\(item.name)")
        }
    }
}
#endif
