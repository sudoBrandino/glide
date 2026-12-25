import Foundation

/// Formatted text on the clipboard (PROTOCOL.md §5.1): what of an HTML fragment or an RTF document goes across.
/// Glide never shows or loads any of it.
///
/// The cleaning never passes markup through: it takes it apart and writes anew what it knows. The sender cleans
/// what the person copied, the receiver what the other computer sent. The reference is tools/glide_clipboard.py;
/// Rust has the same (`formatted.rs`).
public enum ClipboardFormatted {
    /// HTML, RTF, and a picture next to text: each, cleaned.
    public static let maxBytes = 4 << 20

    static let linkMax = 4096

    /// What a program put on the pasteboard as HTML: UTF-8, or UTF-16 (it says so, or every other byte is 0).
    public static func utf8(_ d: Data) -> String {
        let b = [UInt8](d)
        func wide(big: Bool) -> String {
            let units: [UInt16] = (0..<b.count / 2).map { i in
                let x = UInt16(b[2 * i]), y = UInt16(b[2 * i + 1])
                return big ? x << 8 | y : y << 8 | x
            }
            return String(decoding: units.first == 0xFEFF ? units.dropFirst() : units[...], as: UTF16.self)
        }
        if b.starts(with: [0xEF, 0xBB, 0xBF]) { return String(decoding: b[3...], as: UTF8.self) }
        if b.starts(with: [0xFE, 0xFF]) { return wide(big: true) }
        if b.starts(with: [0xFF, 0xFE]) || b.count >= 4 && b[1] == 0 && b[3] == 0 { return wide(big: false) }
        return String(decoding: b, as: UTF8.self)
    }

    /// A cleaned fragment as a document of its own, for programs that take UTF-8 for something else unless it is said.
    public static func document(_ fragment: String) -> Data {
        Data("<html><head><meta charset=\"utf-8\"></head><body>\(fragment)</body></html>".utf8)
    }

    /// HTML -> the fragment that goes across. nil: nothing formatted is left, or it is too large.
    public static func cleanHTML(_ html: String) -> String? {
        guard html.utf8.count <= ClipboardData.maxBytes else { return nil }
        var c = HTMLCleaner(html)
        return c.run()
    }

    /// RTF -> the document that goes across (ASCII). nil: not RTF, too deep or too large.
    public static func cleanRTF(_ rtf: Data) -> Data? {
        guard rtf.count <= ClipboardData.maxBytes, var c = RTFCleaner(rtf) else { return nil }
        return c.run()
    }

    /// Whether an address may stay in a link. It is opened only when somebody clicks it.
    static func isLink(_ v: ArraySlice<UInt8>, _ allowed: (UInt8) -> Bool) -> Bool {
        guard v.count <= linkMax else { return false }
        return ["http://", "https://", "mailto:"].contains { p in
            v.count > p.utf8.count && same(v.prefix(p.utf8.count), p) && v.dropFirst(p.utf8.count).allSatisfy(allowed)
        }
    }

    /// The same but for capital letters (`b` has none).
    static func same(_ a: ArraySlice<UInt8>, _ b: String) -> Bool { a.count == b.utf8.count && zip(a, b.utf8).allSatisfy { lower($0) == $1 } }
    static func lower(_ c: UInt8) -> UInt8 { 0x41...0x5A ~= c ? c | 0x20 : c }
    static func isLetter(_ c: UInt8) -> Bool { 0x61...0x7A ~= c | 0x20 }
    static func isDigit(_ c: UInt8) -> Bool { 0x30...0x39 ~= c }
    static func isHex(_ c: UInt8) -> Bool { isDigit(c) || 0x61...0x66 ~= c | 0x20 }
    static func isSpace(_ c: UInt8) -> Bool { c == 0x20 || c == 9 || c == 10 }

    static func trim(_ b: ArraySlice<UInt8>) -> ArraySlice<UInt8> {
        guard let a = b.firstIndex(where: { !isSpace($0) }), let z = b.lastIndex(where: { !isSpace($0) }) else { return [] }
        return b[a...z]
    }

    /// Where `what` begins in `h`, from `from` on.
    static func find(_ h: [UInt8], _ what: String, _ from: Int, ignoringCase: Bool = false) -> Int? {
        let w = Array(what.utf8), last = h.count - w.count
        var i = from
        while i <= last {
            if h[i] == w[0] {
                var k = 1
                while k < w.count, h[i + k] == w[k] || ignoringCase && lower(h[i + k]) == w[k] { k += 1 }
                if k == w.count { return i }
            }
            i += 1
        }
        return nil
    }

    static func has(_ h: [UInt8], _ what: StaticString, at i: Int) -> Bool {
        guard i + what.utf8CodeUnitCount <= h.count else { return false }
        for k in 0..<what.utf8CodeUnitCount where h[i + k] != what.utf8Start[k] { return false }
        return true
    }
}

/// Text with what else the program offers of the same: as it is there, not cleaned.
public struct FormattedText: Equatable, Sendable {
    /// Nothing formatted is asked for next to a longer text: with its formatting it would be too large, and the
    /// program that copied it might need long to write that.
    public static let maxText = 1 << 20

    /// In wire form (LF line endings).
    public var text: String
    public var html: Data?
    public var rtf: Data?
    /// Only a PNG that the program itself made.
    public var png: Data?

    public init(text: String, html: Data? = nil, rtf: Data? = nil, png: Data? = nil) {
        self.text = text; self.html = html; self.rtf = rtf; self.png = png
    }

    /// Whether the other computer takes any of it (`formats`: `ClipboardData.caps…`) next to this text.
    public static func isWanted(_ text: String, formats: UInt32) -> Bool {
        formats & ClipboardData.capsFormatted != 0 && text.utf8.count <= maxText
    }

    /// A hash of the formatting, for the echo guard. nil: there is none.
    public var look: UInt64? {
        if html == nil, rtf == nil { return nil }
        return fnv1a64(rtf ?? Data(), seed: fnv1a64(html ?? Data()))
    }

    /// What goes across, cleaned. What is too large is left out as a whole: the picture first, then the RTF,
    /// then the HTML. The text itself was checked. `isPicture`: the PNG is one, and not too large to show.
    public func message(seq: UInt32, maxBytes: Int, formats: UInt32, isPicture: (Data) -> Bool) -> ClipboardData {
        var c = ClipboardData(seq: seq, text: text)
        if formats & ClipboardData.capsHTML != 0 { c.html = html.flatMap { ClipboardFormatted.cleanHTML(ClipboardFormatted.utf8($0)) } }
        if formats & ClipboardData.capsRTF != 0 { c.rtf = rtf.flatMap(ClipboardFormatted.cleanRTF) }
        if c.isFormatted, let png, png.count <= ClipboardFormatted.maxBytes, isPicture(png) { c.png = png }
        if c.payloadBytes > maxBytes { c.png = nil }
        if c.payloadBytes > maxBytes { c.rtf = nil }
        if c.payloadBytes > maxBytes { c.html = nil }
        return c
    }
}

public extension ClipboardData {
    /// Received content (§5.1): the formatted text is cleaned here too, whatever the other computer did. There is
    /// none without its text, and none of a secret.
    var cleaned: ClipboardData {
        var c = self
        let takes = text != nil && privacy == .ordinary
        c.html = takes ? html.flatMap(ClipboardFormatted.cleanHTML) : nil
        c.rtf = takes ? rtf.flatMap(ClipboardFormatted.cleanRTF) : nil
        return c
    }
}

// MARK: HTML

/// CSS declarations. The last of a name counts, also against a shorthand before it.
struct ClipboardStyle {
    private(set) var all: [(name: String, value: [UInt8])] = []

    mutating func put(_ name: String, _ value: [UInt8]) {
        all.removeAll { $0.name == name }
        all.append((name, value))
    }

    mutating func add(_ more: ClipboardStyle?) { for d in more?.all ?? [] { put(d.name, d.value) } }

    init() {}

    init(_ css: ArraySlice<UInt8>) {
        for d in css.split(separator: 0x3B) {
            guard let colon = d.firstIndex(of: 0x3A) else { continue }
            let name = String(decoding: ClipboardFormatted.trim(d[..<colon]).map(ClipboardFormatted.lower), as: UTF8.self)
            if Self.names.contains(name), let v = Self.value(d[(colon + 1)...]) { put(name, v) }
        }
    }

    /// A value that names no address and calls nothing but a color.
    static func value(_ v: ArraySlice<UInt8>) -> [UInt8]? {
        var out: [UInt8] = []
        for word in v.split(whereSeparator: ClipboardFormatted.isSpace) {
            if !out.isEmpty { out.append(0x20) }
            out += word.map { $0 == 0x22 ? 0x27 : $0 }
            if out.count > 200 { return nil }
        }
        let letter = { (c: UInt8) in ClipboardFormatted.isLetter(c) || ClipboardFormatted.isDigit(c) || c >= 0x80 }
        guard !out.isEmpty, out.allSatisfy({ letter($0) || marks.contains($0) }), out.filter({ $0 == 0x27 }).count % 2 == 0 else { return nil }
        for i in out.indices where out[i] == 0x28 {
            let name = out[..<i].suffix { letter($0) || $0 == 0x5F || $0 == 0x2D }
            guard ["rgb", "rgba", "hsl", "hsla"].contains(where: { ClipboardFormatted.same(name, $0) }) else { return nil }
        }
        return out
    }

    private static let marks = Set(" #%.,+-'/()!_".utf8)
    private static let names: Set<String> = {
        let sides = ["top", "right", "bottom", "left"]
        var n: Set<String> = [
            "color", "background", "background-color", "font", "font-family", "font-size", "font-style", "font-weight", "font-variant", "text-align",
            "text-decoration", "text-decoration-line", "text-decoration-style", "text-decoration-color", "text-indent", "text-transform", "vertical-align",
            "white-space", "line-height", "letter-spacing", "word-spacing", "direction", "width", "height", "min-width", "max-width",
            "list-style-type", "table-layout", "border", "border-color", "border-style", "border-width", "border-collapse", "border-spacing",
            "border-radius",
        ]
        for p in ["border", "padding", "margin"] {
            n.insert(p)
            for s in sides { n.insert("\(p)-\(s)") }
        }
        for s in sides { for k in ["color", "style", "width"] { n.insert("border-\(s)-\(k)") } }
        return n
    }()
}

private extension ArraySlice where Element == UInt8 {
    /// The longest end of it that is made of such bytes.
    func suffix(_ of: (UInt8) -> Bool) -> ArraySlice<UInt8> {
        guard let i = lastIndex(where: { !of($0) }) else { return self }
        return self[(i + 1)...]
    }
}

private struct HTMLCleaner {
    private typealias F = ClipboardFormatted

    private static let depth = 256
    /// Gone with what is in them.
    private static let raw: Set<String> = [
        "script", "style", "title", "textarea", "xmp", "iframe", "noembed", "noframes", "noscript", "plaintext", "template", "object", "select",
        "audio", "video", "canvas", "datalist",
    ]
    private static let void: Set<String> = [
        "br", "hr", "wbr", "col",
    ]
    /// Their end may be missing, so they don't count as nested.
    private static let loose: Set<String> = [
        "p", "li", "dt", "dd", "tr", "td", "th", "thead", "tbody", "tfoot", "colgroup", "caption", "rb", "rt", "rp",
    ]
    private static let nested: Set<String> = [
        "a", "b", "strong", "i", "em", "u", "s", "strike", "del", "ins", "sub", "sup", "small", "big", "mark", "code", "kbd", "samp", "var", "pre",
        "tt", "q", "cite", "abbr", "dfn", "time", "div", "span", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "dl", "blockquote", "table", "font",
        "center", "address", "article", "section", "header", "footer", "main", "nav", "aside", "figure", "figcaption", "bdi", "bdo", "ruby",
    ]
    /// In the order in which they are written.
    private static let attributes = [
        "dir", "lang", "align", "valign", "bgcolor", "width", "height", "border", "cellpadding", "cellspacing", "colspan", "rowspan", "span",
        "nowrap", "start", "value", "type", "color", "face", "size", "href",
    ]
    private static let kept = Set(attributes + ["class", "style"])
    private static let cell: Set<String> = ["valign", "bgcolor", "width", "height", "colspan", "rowspan", "nowrap"]
    private static let ofTag: [String: Set<String>] = [
        "td": cell, "th": cell, "tr": ["valign", "bgcolor", "height"], "thead": ["valign"], "tbody": ["valign"], "tfoot": ["valign"],
        "table": ["bgcolor", "width", "height", "border", "cellpadding", "cellspacing"], "col": ["span", "width", "valign"],
        "colgroup": ["span", "width", "valign"], "ol": ["start", "type"], "ul": ["type"], "li": ["value", "type"],
        "font": ["color", "face", "size"], "a": ["href"], "hr": ["width"],
    ]
    private static let maxRules = 2000, maxClasses = 8

    private struct Rule: Hashable { var tag: String, name: String }

    private let h: [UInt8]
    private var rules: [Rule: ClipboardStyle] = [:]
    /// How many more selectors are looked at.
    private var budget = 10_000

    init(_ html: String) {
        let b = Array(html.utf8)
        var h: [UInt8] = []
        h.reserveCapacity(b.count)
        for i in b.indices {
            switch b[i] {
            case 13: if i + 1 == b.count || b[i + 1] != 10 { h.append(10) }
            case 0...8, 11...31, 0x7F: break
            default: h.append(b[i])
            }
        }
        self.h = h
    }

    mutating func run() -> String? {
        let n = h.count
        // Windows marks what was copied. The rest is there for its styles and the tags around it.
        let first = F.find(h, "<!--StartFragment-->", 0) ?? 0
        let last = F.find(h, "<!--EndFragment-->", first) ?? n
        var out: [UInt8] = [], open: [String: Int] = [:], depth = 0, tags = false, i = 0
        out.reserveCapacity(min(n, F.maxBytes))
        let past = { [h] (from: Int) in F.find(h, ">", from).map { $0 + 1 } ?? n }
        while i < n {
            if out.count > F.maxBytes { return nil }
            if h[i] != 0x3C {
                while i < n, h[i] != 0x3C {
                    if i >= first, i < last {
                        if h[i] == 0x3E { out += "&gt;".utf8 } else { out.append(h[i]) }
                    }
                    i += 1
                }
                continue
            }
            let next = i + 1 < n ? h[i + 1] : 0, end = next == 0x2F
            if F.has(h, "<!--", at: i) {
                i = F.find(h, "-->", i + 4).map { $0 + 3 } ?? n
                continue
            }
            if next == 0x21 || next == 0x3F || end && !(i + 2 < n && F.isLetter(h[i + 2])) {
                i = past(i)
                continue
            }
            if !end, !F.isLetter(next) {
                if i >= first, i < last { out += "&lt;".utf8 }
                i += 1
                continue
            }
            let start = i + (end ? 2 : 1)
            var stop = start
            while stop < n, !F.isSpace(h[stop]), h[stop] != 0x2F, h[stop] != 0x3E { stop += 1 }
            let tag = String(decoding: h[start..<stop].map(F.lower), as: UTF8.self)
            if end {
                i = past(stop)
                if let c = open[tag], c > 0 {
                    open[tag] = c - 1
                    if Self.nested.contains(tag) { depth -= 1 }
                    out += "</\(tag)>".utf8
                }
                continue
            }
            guard let (attributes, after) = readAttributes(stop) else { break }
            i = after
            if Self.raw.contains(tag) {
                let end = F.find(h, "</" + tag, i, ignoringCase: true) ?? n
                if tag == "style" { readRules(h[i..<end]) }
                i = end
                continue
            }
            let nested = Self.nested.contains(tag), void = Self.void.contains(tag)
            guard nested && depth < Self.depth || void || Self.loose.contains(tag) else { continue }
            var written: [(String, [UInt8])] = []
            if tag != "br", tag != "wbr" {
                let own = Self.ofTag[tag] ?? []
                for a in Self.attributes where a == "dir" || a == "lang" || a == "align" || own.contains(a) {
                    if let v = attributes[a].flatMap({ Self.attribute(a, $0) }) { written.append((a, v)) }
                }
                if tag == "a", written.last?.0 != "href" { continue }
                var style = rules[Rule(tag: tag, name: "")] ?? ClipboardStyle()
                if !rules.isEmpty {
                    for name in (attributes["class"] ?? []).split(whereSeparator: F.isSpace).filter(Self.isName).prefix(Self.maxClasses) {
                        let name = String(decoding: name, as: UTF8.self)
                        style.add(rules[Rule(tag: "", name: name)])
                        style.add(rules[Rule(tag: tag, name: name)])
                    }
                }
                if let s = attributes["style"] { style.add(ClipboardStyle(Self.unquoted(s))) }
                if !style.all.isEmpty { written.append(("style", Array(style.all.map { Array($0.name.utf8) + [0x3A] + $0.value }.joined(separator: [0x3B])))) }
            }
            out.append(0x3C)
            out += tag.utf8
            for (name, v) in written {
                out += " \(name)=\"".utf8
                out += v
                out.append(0x22)
            }
            out.append(0x3E)
            tags = true
            if !void {
                open[tag, default: 0] += 1
                if nested { depth += 1 }
            }
        }
        return tags && out.count <= F.maxBytes ? String(decoding: out, as: UTF8.self) : nil
    }

    /// From after a tag's name: its attributes, the first of a name, and the position after `>`. nil: it never ends.
    private func readAttributes(_ from: Int) -> ([String: ArraySlice<UInt8>], Int)? {
        var out: [String: ArraySlice<UInt8>] = [:], i = from
        let n = h.count
        func spaces() { while i < n, F.isSpace(h[i]) { i += 1 } }
        while true {
            while i < n, F.isSpace(h[i]) || h[i] == 0x2F { i += 1 }
            guard i < n else { return nil }
            if h[i] == 0x3E { return (out, i + 1) }
            let start = i
            i += 1
            while i < n, !F.isSpace(h[i]), h[i] != 0x2F, h[i] != 0x3E, h[i] != 0x3D { i += 1 }
            let nameEnd = i
            var value: ArraySlice<UInt8> = []
            spaces()
            if i < n, h[i] == 0x3D {
                i += 1
                spaces()
                if i < n, h[i] == 0x22 || h[i] == 0x27 {
                    guard let end = h[(i + 1)...].firstIndex(of: h[i]) else { return nil }
                    value = h[(i + 1)..<end]
                    i = end + 1
                } else {
                    let start = i
                    while i < n, !F.isSpace(h[i]), h[i] != 0x3E { i += 1 }
                    value = h[start..<i]
                }
            }
            guard nameEnd - start <= 11 else { continue }  // none that is looked at is longer
            let name = String(decoding: h[start..<nameEnd].map(F.lower), as: UTF8.self)
            if Self.kept.contains(name), out[name] == nil { out[name] = value }
        }
    }

    private static func isName(_ b: ArraySlice<UInt8>) -> Bool { !b.isEmpty && b.allSatisfy { F.isLetter($0) || F.isDigit($0) || $0 == 0x5F || $0 == 0x2D } }

    /// What is written for an attribute.
    private static func attribute(_ name: String, _ value: ArraySlice<UInt8>) -> [UInt8]? {
        let v = F.trim(value)
        func one(of all: [String]) -> [UInt8]? { all.first { F.same(v, $0) }.map { Array($0.utf8) } }
        func digits(_ v: ArraySlice<UInt8>, _ max: Int) -> Bool { 1...max ~= v.count && v.allSatisfy(F.isDigit) }
        let ok: Bool
        switch name {
        case "nowrap": return Array("nowrap".utf8)
        case "dir": return one(of: ["ltr", "rtl", "auto"])
        case "align": return one(of: ["left", "right", "center", "justify"])
        case "valign": return one(of: ["top", "middle", "bottom", "baseline"])
        case "face": return ClipboardStyle.value(unquoted(v)).flatMap { $0.contains(0x28) ? nil : $0 }
        case "href": ok = F.isLink(v) { $0 > 0x20 && $0 != 0x7F && $0 != 0x22 && $0 != 0x3C && $0 != 0x3E && $0 != 0x60 }
        case "lang": ok = 1...35 ~= v.count && v.allSatisfy { F.isLetter($0) || F.isDigit($0) || $0 == 0x2D }
        case "bgcolor", "color": ok = v.first == 0x23 ? 4...9 ~= v.count && v.dropFirst().allSatisfy(F.isHex) : 1...20 ~= v.count && v.allSatisfy(F.isLetter)
        case "width", "height": ok = digits(v.last == 0x25 ? v.dropLast() : v, 5)
        case "border", "cellpadding", "cellspacing": ok = digits(v, 3)
        case "colspan", "rowspan", "span": ok = digits(v, 4) && v.first != 0x30
        case "start", "value": ok = digits(v.first == 0x2D ? v.dropFirst() : v, 6)
        case "type": ok = v.count == 1 && "1aAiI".utf8.contains(v.first!) || one(of: ["disc", "circle", "square"]) != nil
        case "size": ok = digits(v.first == 0x2B || v.first == 0x2D ? v.dropFirst() : v, 1)
        default: ok = false
        }
        return ok ? Array(v) : nil
    }

    /// With the quotation marks that an attribute's value can't hold as they are.
    private static func unquoted(_ v: ArraySlice<UInt8>) -> ArraySlice<UInt8> {
        guard v.contains(0x26) else { return v }
        let v = Array(v)
        var out: [UInt8] = [], i = 0
        while i < v.count {
            if F.has(v, "&quot;", at: i) { out.append(0x22); i += 6 }
            else if F.has(v, "&#34;", at: i) { out.append(0x22); i += 5 }
            else if F.has(v, "&#39;", at: i) { out.append(0x27); i += 5 }
            else if F.has(v, "&apos;", at: i) { out.append(0x27); i += 6 }
            else { out.append(v[i]); i += 1 }
        }
        return out[...]
    }

    /// The simple rules (`td`, `.name`, `td.name`) of a `<style>`: Excel's tables need them.
    private mutating func readRules(_ css: ArraySlice<UInt8>) {
        let raw = Array(css)
        var plain: [UInt8] = [], css: [UInt8] = [], i = 0
        // The marks of a comment in HTML first: together they can't make one in CSS.
        while i < raw.count {
            let mark = F.has(raw, "<!--", at: i) ? 4 : F.has(raw, "-->", at: i) ? 3 : 0
            plain.append(mark > 0 ? 0x20 : raw[i])
            i += max(mark, 1)
        }
        i = 0
        while i < plain.count {
            if F.has(plain, "/*", at: i) {
                css.append(0x20)
                i = F.find(plain, "*/", i + 2).map { $0 + 2 } ?? plain.count
            } else {
                css.append(plain[i])
                i += 1
            }
        }
        i = 0
        while let brace = F.find(css, "{", i) {
            var names = css[i..<brace]
            if let s = names.lastIndex(of: 0x3B) { names = names[(s + 1)...] }
            names = F.trim(names)
            i = brace + 1
            if names.first == 0x40 {
                var depth = 1
                while depth > 0, i < css.count {
                    if css[i] == 0x7B { depth += 1 } else if css[i] == 0x7D { depth -= 1 }
                    i += 1
                }
                continue
            }
            guard let close = F.find(css, "}", brace) else { return }
            i = close + 1
            let style = ClipboardStyle(css[(brace + 1)..<close])
            guard !style.all.isEmpty else { continue }
            for s in names.split(separator: 0x2C, omittingEmptySubsequences: false) {
                guard budget > 0 else { return }
                budget -= 1
                let s = F.trim(s), dot = s.firstIndex(of: 0x2E)
                let tag = s[..<(dot ?? s.endIndex)], name = dot.map { s[($0 + 1)...] }
                guard !s.isEmpty, tag.isEmpty || F.isLetter(tag.first!) && tag.allSatisfy({ F.isLetter($0) || F.isDigit($0) }), name.map(Self.isName) ?? true else { continue }
                let rule = Rule(tag: String(decoding: tag.map(F.lower), as: UTF8.self), name: String(decoding: name ?? [], as: UTF8.self))
                if rules.count < Self.maxRules || rules[rule] != nil { rules[rule, default: ClipboardStyle()].add(style) }
            }
        }
    }
}

// MARK: RTF

private struct RTFCleaner {
    private typealias F = ClipboardFormatted

    private static let depth = 100, maxFonts = 4096, instructionMax = 8192
    /// Gone with the rest of their group, as everything that `\*` marks as optional.
    private static let skipped: Set<String> = [
        "info", "pict", "object", "stylesheet", "header", "headerl", "headerr", "headerf", "footer", "footerl", "footerr", "footerf", "footnote",
        "annotation", "ftnsep", "ftnsepc", "ftncn", "aftnsep", "aftnsepc", "aftncn", "title", "subject", "author", "operator", "manager", "company",
        "category", "keywords", "comment", "doccomm", "hlinkbase", "creatim", "revtim", "printim", "buptim", "nonshppict", "shp", "shpinst",
        "shprslt", "shptxt", "sp", "sn", "sv", "do", "tc", "tcn", "xe", "rxe", "txe", "bkmkstart", "bkmkend", "private", "template", "filetbl",
        "revtbl", "listtable", "listoverridetable", "rsidtbl", "generator", "xmlnstbl", "themedata", "colorschememapping", "datastore",
        "latentstyles", "objdata", "objclass", "objname", "nonesttables", "fldtype",
    ]
    private static let words: Set<String> = [
        "fonttbl", "colortbl", "ansi", "mac", "pc", "pca", "ansicpg", "deff", "deflang", "deflangfe", "uc", "u", "f", "fnil", "froman", "fswiss",
        "fmodern", "fscript", "fdecor", "ftech", "fbidi", "fcharset", "fprq", "cpg", "red", "green", "blue", "plain", "b", "i", "ul", "ulnone", "ulw",
        "uld", "uldb", "uldash", "uldashd", "uldashdd", "ulth", "ulwave", "ulc", "strike", "striked", "sub", "super", "nosupersub", "up", "dn", "fs",
        "cf", "cb", "highlight", "chcbpat", "caps", "scaps", "expnd", "expndtw", "kerning", "lang", "langfe", "ltrch", "rtlch", "pard", "par", "line",
        "tab", "tx", "tqc", "tqr", "tqdec", "ql", "qc", "qr", "qj", "li", "ri", "fi", "lin", "rin", "sa", "sb", "sl", "slmult", "keep", "keepn",
        "widctlpar", "nowidctlpar", "contextualspacing", "ltrpar", "rtlpar", "page", "cbpat", "brdrt", "brdrb", "brdrl", "brdrr", "brdrs", "brdrth",
        "brdrsh", "brdrdb", "brdrdot", "brdrdash", "brdrhair", "brdrnone", "brdrnil", "brdrw", "brdrcf", "brsp", "trowd", "row", "nestrow", "cell",
        "nestcell", "cellx", "intbl", "itap", "lastrow", "irow", "irowband", "trgaph", "trleft", "trql", "trqc", "trqr", "trrh", "trhdr", "trkeep",
        "trftsWidth", "trwWidth", "trautofit", "trpaddl", "trpaddr", "trpaddt", "trpaddb", "trpaddfl", "trpaddfr", "trpaddft", "trpaddfb", "trbrdrt",
        "trbrdrl", "trbrdrb", "trbrdrr", "trbrdrh", "trbrdrv", "clvertalt", "clvertalc", "clvertalb", "clbrdrt", "clbrdrl", "clbrdrb", "clbrdrr",
        "clcbpat", "clwWidth", "clftsWidth", "clNoWrap", "clmgf", "clmrg", "clvmgf", "clvmrg", "clpadl", "clpadr", "clpadt", "clpadb", "clpadfl",
        "clpadfr", "clpadft", "clpadfb", "emdash", "endash", "emspace", "enspace", "qmspace", "bullet", "lquote", "rquote", "ldblquote", "rdblquote",
        "zwj", "zwnj", "zwbo", "zwnbo", "ltrmark", "rtlmark",
    ]
    /// How a word's number is limited; a word that needs one is gone without it.
    private static let limits: [String: ClosedRange<Int>] = ["f": 0...32767, "deff": 0...32767, "u": -32768...65535, "uc": 0...100]

    private struct Group {
        var skip: Bool
        /// Its brace was written, at `at`.
        var open: Bool, at: Int
        var fonts: Bool
        /// A link was written in it.
        var link = false
    }

    /// A control word after its backslash: `number` is nil when it has none, or too many digits.
    private struct Word { var name: String, numbered: Bool, number: Int?, end: Int }

    private let r: [UInt8]
    private var out = Array("{\\rtf1 ".utf8)
    private var i: Int

    init?(_ d: Data) {
        r = [UInt8](d)
        i = 0
        guard F.has(r, "{\\", at: 0), let w = word(2), w.name == "rtf" else { return nil }
        i = w.end
    }

    private func word(_ at: Int) -> Word? {
        var e = at
        while e < r.count, F.isLetter(r[e]) { e += 1 }
        guard e > at else { return nil }
        let name = String(decoding: r[at..<e], as: UTF8.self), digits = e + (e < r.count && r[e] == 0x2D ? 1 : 0)
        var d = digits
        while d < r.count, F.isDigit(r[d]) { d += 1 }
        let numbered = d > digits
        let number = numbered && d - digits <= 10 ? Int(String(decoding: r[e..<d], as: UTF8.self)) : nil
        if numbered { e = d }
        return Word(name: name, numbered: numbered, number: number, end: e < r.count && r[e] == 0x20 ? e + 1 : e)
    }

    /// The rest of the group is left out. true = nothing of it was written.
    @discardableResult private mutating func skip(_ g: inout Group) -> Bool {
        g.skip = true
        guard g.open, out.count == g.at + 1 else { return false }
        out.removeLast()
        g.open = false
        return true
    }

    private mutating func close(_ g: Group) {
        guard g.open else { return }
        if out.count == g.at + 1 { out.removeLast() } else { out.append(0x7D) }
    }

    /// Fonts declared: they come each in a group of its own (`run` counts those), or one after the other in one group.
    private var names = 0

    mutating func run() -> Data? {
        var groups = [Group(skip: false, open: true, at: 0, fonts: false)], fonts = 0
        while i < r.count, !groups.isEmpty {
            if out.count > F.maxBytes { return nil }
            let c = r[i], top = groups.count - 1, skips = groups[top].skip
            i += 1
            switch c {
            case 0x7B:
                if groups[top].fonts { fonts += 1 }
                guard groups.count < Self.depth, fonts <= Self.maxFonts else { return nil }
                groups.append(Group(skip: skips, open: !skips, at: out.count, fonts: groups[top].fonts))
                if !skips { out.append(c) }
            case 0x7D: close(groups.removeLast())
            case 0x5C: control(&groups)
            case _ where skips: break
            case 9: out += "\\tab ".utf8
            case 0x20...0x7E: out.append(c)
            case 0x80...: out += [0x5C, 0x27, Self.hex[Int(c >> 4)], Self.hex[Int(c & 15)]]
            default: break
            }
        }
        while let g = groups.popLast() { close(g) }
        return out.count <= F.maxBytes && names <= Self.maxFonts ? Data(out) : nil
    }

    private static let hex = Array("0123456789abcdef".utf8)

    /// What follows a backslash.
    private mutating func control(_ groups: inout [Group]) {
        let top = groups.count - 1
        var star = false
        if i < r.count, r[i] == 0x2A {
            star = true
            i += 1
            while i < r.count, r[i] == 0x20 || r[i] == 13 || r[i] == 10 { i += 1 }
            guard i < r.count, r[i] == 0x5C else {
                skip(&groups[top])
                return
            }
            i += 1
        }
        if let w = word(i) {
            i = w.end
            if w.name == "bin" { i = min(i + max(w.number ?? 0, 0), r.count) }
            if groups[top].skip { return }
            if w.name == "fldinst" {
                let link = hyperlink(i)
                if skip(&groups[top]), let link, groups[top - 1].open, !groups[top - 1].link {
                    groups[top - 1].link = true
                    out += "\\field {\\*\\fldinst {HYPERLINK \"".utf8
                    out += link
                    out += "\"}}".utf8
                }
            } else if star && w.name != "nesttableprops" || Self.skipped.contains(w.name) {
                skip(&groups[top])
            } else if star {
                out += "\\*\\nesttableprops ".utf8
            } else if w.name == "fldrslt" {
                if top > 0, groups[top - 1].link { out += "\\fldrslt ".utf8 }
            } else if Self.words.contains(w.name) {
                let limit = Self.limits[w.name]
                if w.numbered {
                    guard let n = w.number, limit?.contains(n) ?? (abs(n) < 1 << 31) else { return }
                } else if limit != nil { return }
                if w.name == "fonttbl" { groups[top].fonts = true }
                if w.name == "f", groups[top].fonts { names += 1 }
                out += "\\\(w.name)\(w.number.map(String.init) ?? "") ".utf8
            }
            return
        }
        let symbol = i < r.count ? r[i] : 0
        i += 1
        if star { skip(&groups[top]) }
        if groups[top].skip { return }
        switch symbol {
        case 0x27:
            guard i + 1 < r.count, F.isHex(r[i]), F.isHex(r[i + 1]) else { return }
            out += [0x5C, 0x27, F.lower(r[i]), F.lower(r[i + 1])]
            i += 2
        case 0x7E, 0x2D, 0x5F, 0x5C, 0x7B, 0x7D: out += [0x5C, symbol]
        case 13, 10: out += "\\par ".utf8
        case 9: out += "\\tab ".utf8
        default: break
        }
    }

    /// The address in a field's instruction, from its group's inside. nil too if it has binary data: that may hold
    /// braces, so this would see another end of the group than `run`, and read the rest again and again.
    private func hyperlink(_ from: Int) -> ArraySlice<UInt8>? {
        var text: [UInt8] = [], depth = 1, i = from
        loop: while i < r.count {
            switch r[i] {
            case 0x7B: depth += 1
            case 0x7D:
                depth -= 1
                if depth == 0 { break loop }
            case 0x5C:
                if let w = word(i + 1) {
                    if w.name == "bin" { return nil }
                    i = w.end
                    continue
                }
                i += 1
                if i < r.count, r[i] == 0x5C || r[i] == 0x7B || r[i] == 0x7D { text.append(r[i]) }
                if i < r.count, r[i] == 0x27 { text.append(0) }  // no part of an address that is let through
            case 13, 10: break
            default: text.append(r[i])
            }
            if text.count > Self.instructionMax { return nil }
            i += 1
        }
        let t = text.drop { $0 == 0x20 }
        guard F.same(t.prefix(9), "hyperlink") else { return nil }
        let q = t.dropFirst(9).drop { $0 == 0x20 }
        guard q.count < t.count - 9, q.first == 0x22, let end = q.dropFirst().firstIndex(of: 0x22) else { return nil }
        let url = q.dropFirst()[..<end]
        return F.isLink(url) { 0x21...0x7E ~= $0 && !"\"<>`\\{}".utf8.contains($0) } ? url : nil
    }
}
