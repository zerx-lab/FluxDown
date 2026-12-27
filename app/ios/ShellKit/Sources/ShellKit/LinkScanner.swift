/// 从文字里取链接。规则与界面（`app/src/features/newtask/linksIn.ts`）、Android 外壳一致，
/// 用例共用 `app/src/features/newtask/__tests__/text-links.json`；改规则时三处一起改。
///
/// 从头到尾扫一遍：连着写的几千条链接，耗时只随长度增长。
struct LinkScanner {
    private typealias Prefix = [Unicode.Scalar]

    private static let webPrefixes = ["https://", "http://", "ftp://"].map { Prefix($0.unicodeScalars) }
    /// 外壳不下载它，但它同样标志着另一条链接从这里开始。
    private static let foreignPrefix = Prefix("thunder://".unicodeScalars)
    /// 中文标点、引号与括号。路径里的中文字不算。
    private static let stops = Set("<>\"，。；：！？、“”‘’「」『』（）【】《》〈〉〔〕［］｛｝".unicodeScalars)
    private static let tail = Set(".,;:!?，。；：！？、".unicodeScalars)
    private static let quotes = Set("'`*".unicodeScalars)
    private static let digitExtensions = Set(["7z", "3gp", "3gpp", "3g2", "3ds"].map { Array($0.unicodeScalars) })
    private static let invisible: Set<Unicode.Scalar> = ["\u{200B}", "\u{200C}", "\u{200D}", "\u{2060}", "\u{FEFF}"]

    private let text: [Unicode.Scalar]
    private let extraPrefixes: [Prefix]
    private let prefixes: [Prefix]
    /// 表示「后面是另一条链接」的全部前缀。
    private let boundaries: [Prefix]
    /// 最后一个 `|/` 的位置；之后的竖线链接都不完整，不必再找。
    private let lastClose: Int

    /// - Parameter extraPrefixes: HTTP(S) 与 FTP 之外要取出的链接前缀，小写。
    init(_ text: String, extraPrefixes: [String]) {
        let scalars = text.unicodeScalars.filter { !Self.invisible.contains($0) }.map(\.self)
        self.text = scalars
        self.extraPrefixes = extraPrefixes.map { Prefix($0.unicodeScalars) }
        prefixes = Self.webPrefixes + self.extraPrefixes
        boundaries = prefixes + [Self.foreignPrefix]
        lastClose = scalars.indices.dropLast().last { scalars[$0] == "|" && scalars[$0 + 1] == "/" } ?? -1
    }

    /// 去掉零宽字符：复制来的文字里常有，看不见，也不属于链接。
    static func visible(_ text: String) -> String {
        String(String.UnicodeScalarView(text.unicodeScalars.filter { !invisible.contains($0) }))
    }

    /// 全部链接，按出现次序，除零宽字符外保留原文。
    func links() -> [String] {
        var links: [String] = []
        let first = text.firstIndex { !Self.isSpace($0) }
        // 正处在别的网址里，如 `sftp://…`：里面的网址只是它的一段。
        var isInside = false
        var at = 0
        while at < text.count {
            if Self.endsLink(text[at]) {
                isInside = false
            } else if !isInside, let prefix = prefix(at: at, in: prefixes),
                      case let end = end(of: at, prefix, isLeading: at == first), end > at + prefix.count
            {
                links.append(string(at ..< end))
                at = end
                continue
            } else if matches("://", at: at) {
                isInside = true
            }
            at += 1
        }
        return links
    }

    // MARK: - 一条链接到哪里结束

    private func end(of start: Int, _ prefix: Prefix, isLeading: Bool) -> Int {
        let body = start + prefix.count
        let isExtra = extraPrefixes.contains(prefix)
        if isExtra, let end = endOfFields(from: body) { return end }

        let quote = start > 0 && Self.quotes.contains(text[start - 1]) ? text[start - 1] : nil
        let cut = endOfWord(from: body, quote: quote, isInQuery: prefix.last == "?")
        // 名称（`dn=`）里可以有空格与标点，只有整行都是它时才分得清名称到哪里。
        if isExtra, isLeading, prefix.last == "?", hasName(body ..< cut) { return endOfLine(from: cut) }
        let end = trimmed(start ..< cut)
        return isLeading && !isExtra ? wholeLine(start, body, cut: end) ?? end : end
    }

    /// 到空白、中文标点或 `quote` 为止；`,`、`;`、`|` 后面直接跟着另一条链接时也停，在查询串里则是参数的值。
    ///
    /// - Parameter quote: 紧挨在链接前面的符号，如 Markdown 的 `**…**`。前面没有时，网址自己可以含有它们。
    private func endOfWord(from body: Int, quote: Unicode.Scalar?, isInQuery: Bool) -> Int {
        var isInQuery = isInQuery
        for at in body ..< text.count {
            let scalar = text[at]
            if Self.endsLink(scalar) || scalar == quote { return at }
            switch scalar {
            case "?": isInQuery = true
            case ",", ";", "|":
                if !isInQuery, prefix(at: at + 1, in: boundaries) != nil { return at }
            default: break
            }
        }
        return text.count
    }

    /// 以竖线分隔字段的链接到 `|/` 为止，后面可以再跟一段来源；文件名里可以有空格与任何标点。不完整时返回 nil。
    private func endOfFields(from body: Int) -> Int? {
        guard body < lastClose, text[body] == "|", let end = close(from: body + 1) else { return nil }
        guard matches("|sources,", at: end), let bar = text[(end + 1)...].firstIndex(of: "|"),
              matches("|/", at: bar) else { return end }
        return bar + 2
    }

    private func close(from start: Int) -> Int? {
        for at in start ..< text.count {
            if Self.isNewline(text[at]) { return nil }
            if matches("|/", at: at) { return at + 2 }
        }
        return nil
    }

    private func hasName(_ range: Range<Int>) -> Bool {
        range.contains { matches("dn=", at: $0) && ["?", "&"].contains(text[$0 - 1]) }
    }

    /// 到下一条链接或行尾为止，不含末尾的空白。
    private func endOfLine(from start: Int) -> Int {
        var end = start
        for at in start ..< text.count {
            if Self.isNewline(text[at]) { break }
            if !Self.isSpace(text[at]) {
                end = at + 1
            } else if prefix(at: at + 1, in: boundaries) != nil {
                break
            }
        }
        return end
    }

    /// 整行就是一个链接，只是文件名里有中文标点：截下的部分没有扩展名，整行才有。不是这样时返回 nil。
    private func wholeLine(_ start: Int, _ body: Int, cut: Int) -> Int? {
        guard let slash = (body ..< cut).first(where: { "/?#".unicodeScalars.contains(text[$0]) }), slash > body else { return nil }
        let path = slash + 1
        var lineEnd = text.count
        while Self.isSpace(text[lineEnd - 1]) { lineEnd -= 1 }
        guard cut < lineEnd, !hasExtension(path ..< cut), !text[cut ..< lineEnd].contains(where: Self.isSpace),
              // 后面还有别的链接，扩展名是那一条的。
              !(cut ..< lineEnd).contains(where: { prefix(at: $0, in: boundaries) != nil }) else { return nil }
        let end = trimmed(start ..< lineEnd)
        return end > path && hasExtension(path ..< end) ? end : nil
    }

    /// `.` 加 1-8 位字母数字，后面是 `?`、`#` 或结尾。大小（`1.2GB`）与版本号不算，所以数字开头的只认几种。
    private func hasExtension(_ range: Range<Int>) -> Bool {
        range.contains { dot in
            guard text[dot] == "." else { return false }
            let name = text[(dot + 1) ..< range.upperBound].prefix(9).prefix(while: Self.isASCIIAlphanumeric)
            guard (1 ... 8).contains(name.count), let first = name.first else { return false }
            if ("0" ... "9").contains(first), !Self.digitExtensions.contains(name.map(Self.lowercased)) { return false }
            return name.endIndex == range.upperBound || text[name.endIndex] == "?" || text[name.endIndex] == "#"
        }
    }

    /// 去掉属于句子的末尾标点与不成对的右括号。
    private func trimmed(_ range: Range<Int>) -> Int {
        var round = 0, square = 0
        for scalar in text[range] {
            switch scalar {
            case "(": round -= 1
            case ")": round += 1
            case "[": square -= 1
            case "]": square += 1
            default: break
            }
        }
        var end = range.upperBound
        while end > range.lowerBound {
            let last = text[end - 1]
            if last == ")", round > 0 {
                round -= 1
            } else if last == "]", square > 0 {
                square -= 1
            } else if !Self.tail.contains(last) {
                break
            }
            end -= 1
        }
        return end
    }

    // MARK: - 比较

    /// 从 `at` 开始的链接前缀。`sftp://` 里的 `ftp://` 不算。
    private func prefix(at: Int, in candidates: [Prefix]) -> Prefix? {
        guard let found = candidates.first(where: { matches($0, at: at) }) else { return nil }
        if at > 0, found.first == "f" || found.first == "t" {
            let previous = text[at - 1]
            if Self.isASCIIAlphanumeric(previous) || ["+", ".", "-"].contains(previous) { return nil }
        }
        return found
    }

    private func matches(_ word: String, at: Int) -> Bool { matches(word.unicodeScalars, at: at) }

    /// - Parameter word: 小写；与原文比较时不分大小写。
    private func matches(_ word: some Sequence<Unicode.Scalar>, at: Int) -> Bool {
        var at = at
        for scalar in word {
            guard at < text.count, Self.lowercased(text[at]) == scalar else { return false }
            at += 1
        }
        return true
    }

    private func string(_ range: Range<Int>) -> String {
        var view = String.UnicodeScalarView()
        view.append(contentsOf: text[range])
        return String(view)
    }

    private static func lowercased(_ scalar: Unicode.Scalar) -> Unicode.Scalar {
        ("A" ... "Z").contains(scalar) ? Unicode.Scalar(UInt8(scalar.value) + 32) : scalar
    }

    private static func isASCIIAlphanumeric(_ scalar: Unicode.Scalar) -> Bool {
        ("a" ... "z").contains(lowercased(scalar)) || ("0" ... "9").contains(scalar)
    }

    private static func isSpace(_ scalar: Unicode.Scalar) -> Bool { scalar.properties.isWhitespace }

    private static func isNewline(_ scalar: Unicode.Scalar) -> Bool { Character(scalar).isNewline }

    private static func endsLink(_ scalar: Unicode.Scalar) -> Bool { stops.contains(scalar) || isSpace(scalar) }
}
