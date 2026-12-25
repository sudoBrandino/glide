import Foundation
import zlib

/// The Mac's download, looked at before anything of it is written. macOS's own program unpacks it, and
/// only then can the app's signature be checked, so nothing in it may lead out of the folder. The
/// reference is `mac_zip` in tools/glide_update.py, with the cases in docs/update-vectors.json.
public enum UpdateZip {
    /// A link may only be one of these, to the program next to it.
    private static let links = ["Glide.app/Contents/MacOS/glide-host", "Glide.app/Contents/MacOS/glide-viewer"]
    /// All of it, unpacked.
    private static let maxApp = 1 << 29
    private enum Kind { case folder, file, link }

    /// What is wrong with it, or nil: only files and folders of Glide.app, each in a folder that is there
    /// already, and Glide's two links. Both lists of names that a zip has are the same, with nothing in
    /// between: neither between two entries nor inside one, where a program that reads from the start would
    /// find it. So every entry is unpacked, in memory.
    public static func problem(_ data: Data) -> String? {
        let b = [UInt8](data)
        func u16(_ i: Int) -> Int { Int(b[i]) | Int(b[i + 1]) << 8 }
        func u32(_ i: Int) -> Int { u16(i) | u16(i + 2) << 16 }
        func isAt(_ i: Int, _ mark: [UInt8]) -> Bool { b[i..<(i + 4)].elementsEqual([0x50, 0x4B] + mark) }
        let last = b.count - 22
        guard last >= 0, isAt(last, [5, 6]) else { return "no end, or something after it" }
        let count = u16(last + 10), start = u32(last + 16)
        guard u16(last + 4) == 0, u16(last + 6) == 0, u16(last + 8) == count, (1...1000).contains(count), start + u32(last + 12) == last, u16(last + 20) == 0 else {
            return "its table isn’t at the end"
        }
        var at = start, end = 0, total = 0, kinds: [String: Kind] = [:]
        for _ in 0..<count {
            guard at + 46 <= last else { return "its table is cut off" }
            let entry = at, flags = u16(at + 8), method = u16(at + 10), crc = u32(at + 16), packed = u32(at + 20), whole = u32(at + 24)
            let name = at + 46, nameEnd = name + u16(at + 28)
            at = nameEnd + u16(entry + 30)
            guard isAt(entry, [1, 2]), at <= last, b[entry + 5] == 3, flags & ~8 == 0, method == 0 || method == 8, u16(entry + 32) == 0, u16(entry + 34) == 0,
                  isExtra(b[nameEnd..<at]) else { return "an entry of a kind that isn’t used" }
            let mode = u32(entry + 38) >> 16, offset = u32(entry + 42)
            let kind: Kind? = [0o040000: .folder, 0o100000: .file, 0o120000: .link][mode & 0o170000]
            guard b[name..<nameEnd].allSatisfy({ $0 < 0x80 }) else { return "a strange name" }
            let text = String(decoding: b[name..<nameEnd], as: UTF8.self)
            let path = kind == .folder && text.hasSuffix("/") ? String(text.dropLast()) : text
            let parts = path.split(separator: "/", omittingEmptySubsequences: false)
            guard parts.allSatisfy(isPart), parts[0] == "Glide.app", (kind == .folder) == text.hasSuffix("/") else { return "a name outside Glide.app" }
            guard let kind, mode & 0o7000 == 0, kind != .folder || whole == 0, kinds[path.lowercased()] == nil else { return "a strange entry, or one that is there twice" }
            guard parts.count == 1 || kinds[parts.dropLast().joined(separator: "/").lowercased()] == .folder else { return "an entry without its folder" }
            guard offset == end, offset + 30 <= start else { return "something between two entries" }
            let localName = offset + 30, localExtra = localName + u16(offset + 26), content = localExtra + u16(offset + 28), after = content + packed
            end = after + (flags & 8 != 0 ? 16 : 0)
            let local = [u32(offset + 14), u32(offset + 18), u32(offset + 22)], sizes = [crc, packed, whole]
            guard end <= start, isAt(offset, [3, 4]), u16(offset + 6) == flags, u16(offset + 8) == method, b[localName..<localExtra].elementsEqual(b[name..<nameEnd]),
                  isExtra(b[localExtra..<content]), local == sizes || (flags & 8 != 0 && local == [0, 0, 0]),
                  flags & 8 == 0 || (isAt(after, [7, 8]) && [u32(after + 4), u32(after + 8), u32(after + 12)] == sizes) else {
                return "an entry that its table describes in another way"
            }
            total += whole
            guard total <= maxApp, method != 0 || (packed == whole && flags & 8 == 0) else { return "a size that can’t be, or can’t be told" }
            guard isWhole(b[content..<after], packed: method != 0, crc: crc, size: whole) else { return "an entry that isn’t what its table says" }
            guard kind != .link || (links.contains(path) && method == 0 && b[content..<after].elementsEqual("Glide".utf8)) else { return "a link that isn’t Glide’s" }
            kinds[path.lowercased()] = kind
        }
        return end == start && at == last ? nil : "something between the entries and the table"
    }

    /// What is packed ends exactly where its entry ends, and is what the table says.
    private static func isWhole(_ data: ArraySlice<UInt8>, packed: Bool, crc: Int, size: Int) -> Bool {
        data.withUnsafeBufferPointer { p -> Bool in
            // It isn't changed: zlib's C type just doesn't say so.
            let start = UnsafeMutablePointer(mutating: p.baseAddress)
            guard packed else { return p.count == size && Int(crc32(0, start, uInt(p.count))) == crc }
            var z = z_stream()
            guard !p.isEmpty, inflateInit2_(&z, -MAX_WBITS, ZLIB_VERSION, Int32(MemoryLayout<z_stream>.size)) == Z_OK else { return false }
            defer { inflateEnd(&z) }
            (z.next_in, z.avail_in) = (start, uInt(p.count))
            var part = [UInt8](repeating: 0, count: 1 << 16), sum = crc32(0, nil, 0), got = 0
            while true {
                let (r, n) = part.withUnsafeMutableBufferPointer { out -> (Int32, Int) in
                    (z.next_out, z.avail_out) = (out.baseAddress, uInt(out.count))
                    let r = inflate(&z, Z_NO_FLUSH), n = out.count - Int(z.avail_out)
                    sum = crc32(sum, out.baseAddress, uInt(n))
                    return (r, n)
                }
                got += n
                if r == Z_STREAM_END { return z.avail_in == 0 && got == size && Int(sum) == crc }
                // It needs more than there is, or isn't packed data at all.
                guard r == Z_OK, n > 0 || z.avail_in > 0, got <= size else { return false }
            }
        }
    }

    /// Times and owners, as `ditto` writes them, and nothing else.
    private static func isExtra(_ x: ArraySlice<UInt8>) -> Bool {
        var x = x
        while !x.isEmpty {
            let i = x.startIndex
            guard x.count >= 4, [[0x55, 0x58], [0x55, 0x54], [0x75, 0x78]].contains([x[i], x[i + 1]]) else { return false }
            let n = 4 + Int(x[i + 2]) + Int(x[i + 3]) << 8
            guard x.count >= n else { return false }
            x = x.dropFirst(n)
        }
        return true
    }

    /// One name: letters, digits, `. _ + -` and spaces, and not one that begins with a dot or a space.
    private static func isPart(_ s: Substring) -> Bool {
        let more: Set<UInt8> = [0x2E, 0x5F, 0x2B, 0x20, 0x2D]
        guard let first = s.utf8.first, first != 0x2E, first != 0x20 else { return false }
        return s.utf8.allSatisfy { (0x30...0x39).contains($0) || (0x41...0x5A).contains($0) || (0x61...0x7A).contains($0) || more.contains($0) }
    }
}
