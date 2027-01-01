import CryptoKit
import Foundation

// Updating Glide (docs/design/UPDATES.md): the signed list of a release's downloads. The reference is
// tools/glide_update.py, and docs/update-vectors.json has the cases.

/// A copy of Glide on a Mac, for the question who updates it.
public struct MacCopy: Equatable, Sendable {
    /// Settings of an organization, or its LaunchAgent for every user.
    public var managed = false
    /// Homebrew's folder for the cask.
    public var homebrew = false
    /// An app in Applications, not a download that macOS runs from somewhere else.
    public var installed = true
    /// Signed with a certificate, so that a new version can be known by it. Not a build of one's own.
    public var signed = true
    /// Both of the project’s keys are in the app.
    public var updatable = true
    /// This user may replace it without being asked for a password.
    public var writable = true
    public init() {}

    public var updatedBy: UpdatedBy {
        if managed { return .organization }
        if homebrew { return .homebrew }
        guard installed, signed, updatable else { return .byHand }
        return writable ? .itself : .organization
    }
}

/// Release versions in order: `1.2.3`, and `1.2.3-rc.1` before it.
public struct ReleaseVersion: Comparable, Sendable {
    private enum Part: Equatable, Sendable { case number(UInt64), text(String) }
    private let core: [Int]
    /// Empty: a release.
    private let pre: [Part]

    /// nil: not a version.
    public init?(_ s: String) {
        let halves = s.split(separator: "-", maxSplits: 1, omittingEmptySubsequences: false)
        let numbers = halves[0].split(separator: ".", omittingEmptySubsequences: false).map(Self.number)
        guard numbers.count == 3, !numbers.contains(nil) else { return nil }
        core = numbers.compactMap { $0 }
        guard halves.count == 2 else { pre = []; return }
        let p = halves[1].utf8
        guard (1...64).contains(p.count), p.allSatisfy({ Self.isDigit($0) || Self.isLetter($0) || $0 == 0x2D || $0 == 0x2E }) else { return nil }
        pre = halves[1].split(separator: ".", omittingEmptySubsequences: false).map { x in
            if !x.isEmpty, x.utf8.count < 19, x.utf8.allSatisfy(Self.isDigit), let n = UInt64(x) { return .number(n) }
            return .text(String(x))
        }
    }

    private static func isDigit(_ b: UInt8) -> Bool { (0x30...0x39).contains(b) }
    private static func isLetter(_ b: UInt8) -> Bool { (0x41...0x5A).contains(b) || (0x61...0x7A).contains(b) }

    private static func number(_ s: Substring) -> Int? {
        guard (1...6).contains(s.utf8.count), s.utf8.allSatisfy(isDigit), s == "0" || s.utf8.first != 0x30 else { return nil }
        return Int(s)
    }

    public var isRelease: Bool { pre.isEmpty }

    public static func < (a: ReleaseVersion, b: ReleaseVersion) -> Bool {
        if a.core != b.core { return a.core.lexicographicallyPrecedes(b.core) }
        if a.isRelease || b.isRelease { return !a.isRelease }
        for (x, y) in zip(a.pre, b.pre) where x != y {
            switch (x, y) {
            case let (.number(m), .number(n)): return m < n
            case let (.text(m), .text(n)): return m.utf8.lexicographicallyPrecedes(n.utf8)
            case (.number, .text): return true
            case (.text, .number): return false
            }
        }
        return a.pre.count < b.pre.count
    }

    /// Is `a` older than `b`? No, if one of them isn't a version.
    public static func older(_ a: String, _ b: String) -> Bool {
        guard let a = ReleaseVersion(a), let b = ReleaseVersion(b) else { return false }
        return a < b
    }
}

/// The project's public keys (packaging/update-keys.txt), in the order of the file: the one in use
/// first, then the spare.
public struct UpdateKeys: Sendable {
    private struct Key: Sendable {
        /// What the file calls it, for people.
        let label: String
        let ed25519: Data
        let partner: Data
        /// `UpdateMemory` knows the pair by its Ed25519 key, as copies without partners do.
        var name: String { ed25519.base64EncodedString() }
    }

    private let keys: [Key]
    /// In base64, by which `UpdateMemory` knows them.
    private var withdrawn: Set<String> = []

    /// A label and two base64 keys per line. Two complete pairs, or no keys at all.
    public init(pairs file: Data) {
        let found = Self.read(file) ?? []
        keys = found.count == 2 ? found : []
    }

    /// By bytes: for Swift's text, more than these are line ends and spaces.
    private static func read(_ file: Data) -> [Key]? {
        var names: Set<String> = [], found: [Key] = []
        let lines = file.split(separator: 0x0A, omittingEmptySubsequences: false)
        for (i, raw) in lines.enumerated() {
            let line = i < lines.count - 1 && raw.last == 0x0D ? raw.dropLast() : raw
            guard line.allSatisfy({ (0x20...0x7E).contains($0) }) else { return nil }
            let parts = line.prefix { $0 != 0x23 }.split(separator: 0x20).map { String(decoding: $0, as: UTF8.self) }
            if parts.isEmpty { continue }
            guard found.count < 2, parts.count == 3, let k = UpdateList.base64(parts[1]), k.count == 32, validPoint(k),
                  !found.contains(where: { $0.ed25519 == k }), names.insert(parts[0]).inserted,
                  (try? Curve25519.Signing.PublicKey(rawRepresentation: k)) != nil else { return nil }
            guard let partner = UpdateList.base64(parts[2]), partner.count == UpdateSignature65.publicKeySize,
                  !found.contains(where: { $0.partner == partner }) else { return nil }
            found.append(Key(label: parts[0], ed25519: k, partner: partner))
        }
        return found
    }

    /// The points of small order, by their y: anybody can sign for such a key.
    private static let weak: Set<String> = {
        let end = String(repeating: "f", count: 60)
        return [String(repeating: "0", count: 64), "01" + String(repeating: "0", count: 62), "ec" + end + "7f", "ed" + end + "7f", "ee" + end + "7f",
                "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05", "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a"]
    }()

    /// Importing a raw CryptoKit key can check only its length. Match the reference's
    /// public-key validation before accepting either pair. This never handles secrets.
    private static func validPoint(_ key: Data) -> Bool {
        var y = Data(key)
        y[31] &= 0x7F
        guard !weak.contains(y.hex) else { return false }

        // Base 2^15, 17 limbs. Fold 2^255 back to 19 modulo 2^255 - 19.
        let mask: UInt64 = 32767
        var point = [UInt64](repeating: 0, count: 17)
        for i in 0..<255 where y[i / 8] & (1 << (i % 8)) != 0 { point[i / 15] |= 1 << (i % 15) }
        func product(_ a: [UInt64], _ b: [UInt64]) -> [UInt64] {
            var r = [UInt64](repeating: 0, count: 17)
            for i in 0..<17 {
                for j in 0..<17 { r[(i + j) % 17] += a[i] * b[j] * (i + j < 17 ? 1 : 19) }
            }
            repeat {
                for i in 0..<16 { r[i + 1] += r[i] >> 15; r[i] &= mask }
                r[0] += 19 * (r[16] >> 15)
                r[16] &= mask
            } while r[0] > mask
            return r
        }
        // x² = 121666 (y² - 1) / (121666 - 121665 y²). Multiplying by
        // the denominator instead preserves whether the result is a square.
        var p = [UInt64](repeating: mask, count: 17)
        p[0] -= 18
        let yy = product(point, point)
        var numerator = zip(yy, p).map { $0 + $1 }
        numerator[0] -= 1
        var denominator = zip(p, yy).map { (2 * $0 - $1) * 121665 }
        denominator[0] += 121666
        var factor = product(numerator, denominator)
        var scale = [UInt64](repeating: 0, count: 17)
        scale[0] = 121666
        factor = product(factor, scale)
        // Euler's criterion. The exponent (p - 1) / 2 has all bits except 0 and 3 set below bit 254.
        var one = [UInt64](repeating: 0, count: 17)
        one[0] = 1
        var result = one
        for i in 0..<254 {
            if i != 0 && i != 3 { result = product(result, factor) }
            factor = product(factor, factor)
        }
        p[0] += 1
        return result == one || result == p
    }

    /// In base64, in the order of the file.
    public var names: [String] { keys.map(\.name) }

    /// One line of the file.
    public struct Entry: Equatable, Sendable {
        public let name, ed25519: String
        public let mldsa65: String
    }

    /// As the file has them, the withdrawn ones too.
    public var entries: [Entry] { keys.map { Entry(name: $0.label, ed25519: $0.name, mldsa65: $0.partner.base64EncodedString()) } }

    /// The list that a release has for these keys, and how long it may be.
    public var listName: String { "glide-update-2.txt" }
    public var maxBytes: Int { UpdateList.maxBytes }

    public var count: Int { keys.count }

    /// Both keys are there: the one in use and the spare. With one alone the project could never move
    /// to another, so nothing is installed then.
    public var isComplete: Bool { keys.count == 2 }

    /// The same, but nothing that these keys signed counts any more.
    public func without(_ withdrawn: [String]) -> UpdateKeys {
        var k = self
        k.withdrawn = Set(withdrawn)
        return k
    }

    /// The keys that a list from `key` withdraws: all before it. So a mistake with the key in use, or its
    /// theft, can be put right with the spare, whatever it has signed until then.
    func before(_ key: String) -> [String] { Array(names.prefix { $0 != key }) }

    /// Only the Ed25519 signer's own partner may sign the complete inner file.
    func signer(_ message: Data, _ signature: Data, second: (message: Data, signature: Data)) -> String? {
        guard let k = keys.first(where: {
            !withdrawn.contains($0.name) && (try? Curve25519.Signing.PublicKey(rawRepresentation: $0.ed25519))?.isValidSignature(signature, for: message) == true
        }) else { return nil }
        guard UpdateSignature65.verify(publicKey: k.partner, message: second.message, context: Data(UpdateList.secondMagic.utf8), signature: second.signature) else { return nil }
        return k.name
    }
}

/// The signed list of one release.
public struct UpdateList: Equatable, Sendable {
    /// Why a list isn't used.
    public enum Refused: String, Error, CustomStringConvertible, Sendable {
        /// Not signed with one of the project's keys.
        case signature
        case format
        /// Behind the last one seen, or too old to say that nothing newer exists.
        case old
        /// Signed later than now.
        case future
        public var description: String {
            switch self {
            case .signature: return "it isn’t signed by the Glide project"
            case .format: return "it can’t be read"
            case .old: return "it is out of date"
            case .future: return "its date is in the future; is this Mac’s clock right?"
            }
        }
    }

    public struct Member: Equatable, Sendable {
        public let name: String, size: Int, sha256: String
    }

    /// One download. `contents`: the files inside (Windows).
    public struct Download: Equatable, Sendable {
        public let system: String, name: String, size: Int, sha256: String, contents: [Member]

        /// The bytes are the ones the list names.
        public func matches(_ data: Data) -> Bool {
            data.count == size && Data(SHA256.hash(data: data)).hex == sha256
        }
    }

    public struct Note: Equatable, Sendable {
        /// "new", "changed", "fixed".
        public let kind: String, text: String
        public init(kind: String, text: String) { self.kind = kind; self.text = text }
    }

    public let version: String, date: String
    /// When it was signed, in seconds since 1970: it only rises.
    public let number: UInt64
    public let files: [Download], notes: [Note]
    /// The key that signed it, in base64.
    public fileprivate(set) var key = ""

    public init(version: String, date: String, number: UInt64, files: [Download], notes: [Note]) {
        self.version = version; self.date = date; self.number = number; self.files = files; self.notes = notes
    }

    /// The list with its Ed25519 signature: glide-update.txt.
    public static let maxInner = 64 * 1024
    /// The longest list of any form: that, and the line with the second signature before it.
    public static let maxBytes = secondLine + maxInner
    /// "glide-update-mldsa65-v1", a space, 4412 characters of base64 and a line feed.
    static let secondLine = 4437
    /// Also the context of that signature.
    static let secondMagic = "glide-update-mldsa65-v1"
    static let maxDownload = 200 << 20
    private static let magic = "glide-update-v1"
    /// A list signed longer ago can't say that nothing newer exists.
    private static let maxAge: UInt64 = 366 * 86400
    /// A list signed later than this from now isn't used: once remembered, its number would keep every
    /// honest one out.
    private static let maxAhead: UInt64 = 2 * 86400

    /// The list in `data`, if it is signed with one of `keys`. Nothing in it is read before that, and
    /// nothing is opened unless they are complete.
    public static func open(_ data: Data, keys: UpdateKeys) throws -> UpdateList {
        let data = Data(data)
        guard keys.isComplete, data.count <= maxBytes else { throw Refused.format }
        let line = data.prefix(secondLine), inner = Data(data.dropFirst(secondLine)), start = Data((secondMagic + " ").utf8)
        // Byte by byte: what isn't exactly this is another file.
        guard line.count == secondLine, line.last == 0x0A, line.starts(with: start),
              let second = base64(String(decoding: line.dropFirst(start.count).dropLast(), as: UTF8.self)), second.count == UpdateSignature65.signatureSize else { throw Refused.format }
        return try openInner(inner) { keys.signer($0, $1, second: (inner, second)) }
    }

    /// `signer`: the key that made a signature over a message, if everything it takes is right.
    private static func openInner(_ data: Data, signer: (Data, Data) -> String?) throws -> UpdateList {
        guard data.count <= maxInner, let end = data.firstIndex(of: 0x0A) else { throw Refused.format }
        let line = String(decoding: data[..<end], as: UTF8.self)
        guard line.hasPrefix(magic + " "), let signature = base64(String(line.dropFirst(magic.count + 1))), signature.count == 64 else { throw Refused.format }
        let payload = Data(data[(end + 1)...])
        guard let key = signer(Data((magic + "\n").utf8) + payload, signature) else { throw Refused.signature }
        guard String(data: payload, encoding: .utf8) != nil, var list = (try? JSONDecoder().decode(Raw.self, from: payload))?.list else { throw Refused.format }
        list.key = key
        return list
    }

    /// Not signed later than now, give or take a clock that is wrong.
    func inTime(now: UInt64) throws {
        if number > now, number - now > Self.maxAhead { throw Refused.future }
    }

    /// Does it have something newer than `running`? `seenNumber`, `seenVersion`: the highest that this
    /// computer has seen from the key that signed it. `now`: seconds since 1970.
    public func isNewer(than running: String, seenNumber: UInt64, seenVersion: String, now: UInt64) throws -> Bool {
        try inTime(now: now)
        if number < seenNumber || ReleaseVersion.older(version, seenVersion) { throw Refused.old }
        if ReleaseVersion.older(running, version) { return true }
        if now > number, now - number > Self.maxAge { throw Refused.old }
        return false
    }

    /// The download for a Mac: the one for all Macs, or one for Apple silicon alone, if that is all there is.
    public func forMac(appleSilicon: Bool) -> Download? {
        files.first { $0.system == "macos-universal" } ?? (appleSilicon ? files.first { $0.system == "macos-arm64" } : nil)
    }

    /// Strict: padded, and nothing but what encoding gives.
    static func base64(_ s: String) -> Data? {
        guard !s.isEmpty, let d = Data(base64Encoded: s), d.base64EncodedString() == s else { return nil }
        return d
    }

    // MARK: Reading

    private static func downloadName(_ system: String, _ version: String) -> String? {
        ["macos-universal", "macos-arm64", "windows-x64"].contains(system) ? "Glide-\(version)-\(system).zip" : nil
    }

    private static func isHash(_ s: String) -> Bool {
        s.utf8.count == 64 && s.utf8.allSatisfy { (0x30...0x39).contains($0) || (0x61...0x66).contains($0) }
    }

    private static func isMemberName(_ s: String) -> Bool {
        let b = Array(s.utf8)
        func word(_ c: UInt8) -> Bool { (0x30...0x39).contains(c) || (0x41...0x5A).contains(c) || (0x61...0x7A).contains(c) }
        guard (1...64).contains(b.count), word(b[0]), b[b.count - 1] != 0x2E else { return false }
        return b.allSatisfy { word($0) || $0 == 0x2E || $0 == 0x5F || $0 == 0x2D }
    }

    private static func isDate(_ s: String) -> Bool {
        let b = Array(s.utf8)
        return b.count == 10 && b.enumerated().allSatisfy { $0 == 4 || $0 == 7 ? $1 == 0x2D : (0x30...0x39).contains($1) }
    }

    /// Plain text: no control characters, and none that change the direction of what follows.
    private static func clean(_ text: String) -> String {
        var out = String.UnicodeScalarView()
        for c in text.unicodeScalars where out.count < 300 {
            switch c.value {
            case 0..<0x20, 0x7F...0x9F, 0x2028, 0x2029, 0x202A...0x202E, 0x2066...0x2069: continue
            default: out.append(c)
            }
        }
        return String(out)
    }

    private struct RawMember: Decodable { let name: String, size: Int, sha256: String }
    private struct RawNote: Decodable { let kind: String, text: String }
    private struct RawFile: Decodable {
        let system: String
        /// nil: for a system this version doesn't know.
        let body: Body?
        struct Body: Decodable { let name: String, size: Int, sha256: String, contents: [RawMember]? }
        enum Key: String, CodingKey { case system = "for" }
        init(from d: Decoder) throws {
            system = try d.container(keyedBy: Key.self).decode(String.self, forKey: .system)
            body = downloadName(system, "") == nil ? nil : try Body(from: d)
        }
    }

    private struct Raw: Decodable {
        let type: String, version: String, date: String, number: UInt64, files: [RawFile], notes: [RawNote]?

        /// nil: something in it isn't as it must be.
        var list: UpdateList? {
            guard type == "glide-update", isDate(date), ReleaseVersion(version)?.isRelease == true, !version.contains("-"),
                  (1...8).contains(files.count), (notes ?? []).count <= 40, (1...(1 << 53)).contains(number) else { return nil }
            func sized(_ n: Int) -> Bool { (1...maxDownload).contains(n) }
            var downloads: [Download] = []
            for f in files {
                guard let b = f.body else { continue }
                guard b.name == downloadName(f.system, version), sized(b.size), isHash(b.sha256), !downloads.contains(where: { $0.system == f.system }) else { return nil }
                var members: [Member] = []
                if f.system == "windows-x64" {
                    guard let contents = b.contents, contents.count <= 16 else { return nil }
                    for m in contents {
                        guard isMemberName(m.name), sized(m.size), isHash(m.sha256), !members.contains(where: { $0.name.lowercased() == m.name.lowercased() }) else { return nil }
                        members.append(Member(name: m.name, size: m.size, sha256: m.sha256))
                    }
                    guard members.contains(where: { $0.name == "Glide.exe" }) else { return nil }
                }
                downloads.append(Download(system: f.system, name: b.name, size: b.size, sha256: b.sha256, contents: members))
            }
            let lines = (notes ?? []).map { Note(kind: ["new", "fixed"].contains($0.kind) ? $0.kind : "changed", text: clean($0.text)) }
            return UpdateList(version: version, date: date, number: number, files: downloads, notes: lines)
        }
    }
}
