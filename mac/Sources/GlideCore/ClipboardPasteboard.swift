import AppKit
import Foundation

/// NSPasteboard side of clipboard sync (PROTOCOL.md §5). Takes the pasteboard as a parameter so
/// the selftest can use a private named pasteboard instead of the user's general one.

/// Why local content is not sent (logged by the caller).
public struct ClipboardRefusal: Error, Equatable {
    public let reason: String
    public init(_ reason: String) { self.reason = reason }
}

/// What the local pasteboard holds, as read for sending.
public enum PasteboardContent: Equatable {
    /// Text in wire form (LF line endings).
    case text(String)
    /// The same with its formatting (§5.1): only for a peer that takes that, and never a secret.
    case formatted(FormattedText)
    /// An existing `public.png` representation (sent byte-for-byte).
    case png(Data)
    /// Only TIFF: converted to PNG by `message`.
    case tiff(Data)
    /// Files copied in Finder (only when announcing them was negotiated, §6.7): never sent as a
    /// clipboard message.
    case files([URL])
    /// Marked transient / auto-generated / concealed (nspasteboard.org): not sent.
    case skipped(String)
    indirect case concealed(PasteboardContent)
    case clear

    /// Echo-guard hash (cheap; computed before any conversion).
    public var hash: UInt64? {
        switch self {
        case let .text(t): return ClipboardEchoGuard.hash(format: ClipboardData.formatText, Data(t.utf8))
        case let .formatted(f): return ClipboardEchoGuard.hash(format: ClipboardData.formatText, Data(f.text.utf8))
        case let .png(d), let .tiff(d): return ClipboardEchoGuard.hash(format: ClipboardData.formatPNG, d)
        case let .concealed(content): return content.hash.map { ~$0 }
        case .clear: return ClipboardEchoGuard.hash(format: 3, Data())
        case .skipped, .files: return nil
        }
    }

    /// The echo guard's hash of its formatting.
    public var look: UInt64? { if case let .formatted(f) = self { return f.look } else { return nil } }

    /// The copied files, if that is what was copied.
    public var fileURLs: [URL]? {
        switch self {
        case let .files(urls): return urls
        case let .concealed(content): return content.fileURLs
        default: return nil
        }
    }

    /// Whether a peer that takes `formats` (`ClipboardCaps`) takes this. A clear has no content.
    public func isTaken(formats: UInt32) -> Bool {
        switch self {
        case .text, .formatted: return formats & ClipboardData.capsText != 0
        case .png, .tiff: return formats & ClipboardData.capsPNG != 0
        case let .concealed(content): return content.isTaken(formats: formats)
        case .files, .skipped, .clear: return true
        }
    }

    public var needsConversion: Bool {
        switch self {
        case .tiff, .formatted: return true
        case let .concealed(content): return content.needsConversion
        default: return false
        }
    }

    /// Build the message to send. TIFF -> PNG conversion happens here (can take tens of ms for a
    /// large image: call it off the main thread when `needsConversion`), and formatted text is cleaned, of the
    /// kinds in `formats` (`ClipboardData.caps…`). Never truncates.
    public func message(seq: UInt32, maxBytes: Int, formats: UInt32 = 0) -> Result<ClipboardData, ClipboardRefusal> {
        let limit = min(maxBytes, ClipboardData.maxBytes)
        switch self {
        case let .text(t):
            let n = t.utf8.count
            if n > limit { return .failure(.init("text too large (\(clipboardSize(n)) > \(clipboardSize(limit))), not sent")) }
            return .success(ClipboardData(seq: seq, text: t))
        case let .formatted(f):
            guard f.text.utf8.count <= limit else { return PasteboardContent.text(f.text).message(seq: seq, maxBytes: maxBytes) }
            return .success(f.message(seq: seq, maxBytes: limit, formats: formats) { ClipboardPNG.refusal($0) == nil })
        case let .png(p):
            if p.count > limit { return .failure(.init("image too large (\(clipboardSize(p.count)) PNG > \(clipboardSize(limit))), not sent")) }
            return .success(ClipboardData(seq: seq, png: p))
        case let .tiff(t):
            guard let rep = NSBitmapImageRep(data: t), let p = rep.representation(using: .png, properties: [:]) else {
                return .failure(.init("could not convert TIFF image to PNG, not sent"))
            }
            if p.count > limit {
                return .failure(.init("image too large (\(rep.pixelsWide)x\(rep.pixelsHigh), \(clipboardSize(p.count)) PNG > \(clipboardSize(limit))), not sent"))
            }
            return .success(ClipboardData(seq: seq, png: p))
        case let .concealed(content):
            return content.message(seq: seq, maxBytes: maxBytes).map { data in
                var data = data
                data.privacy = .concealed
                return data
            }
        case .clear: return .success(ClipboardData(seq: seq, privacy: .clear))
        case let .skipped(why):
            return .failure(.init(why))
        case .files: return .failure(.init("copied files are announced, not sent"))
        }
    }
}

/// Untrusted PNG validation, done before anything decodes the image (decompression bombs).
public enum ClipboardPNG {
    /// Largest image accepted from the peer: 64 Mpx (= 256 MB RGBA), same as the Windows viewer.
    public static let maxPixels = 64 << 20

    /// Width/height from the PNG signature + IHDR (which must be the first chunk). Nil if the data
    /// is not a well-formed PNG header.
    public static func dimensions(_ d: Data) -> (width: Int, height: Int)? {
        let b = [UInt8](d.prefix(33))
        let sig: [UInt8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
        guard b.count == 33, Array(b[0..<8]) == sig else { return nil }
        let be = { (o: Int) -> Int in Int(b[o]) << 24 | Int(b[o + 1]) << 16 | Int(b[o + 2]) << 8 | Int(b[o + 3]) }
        guard be(8) == 13, b[12...15].elementsEqual("IHDR".utf8) else { return nil }
        return (be(16), be(20))
    }

    /// Nil if acceptable, else why not.
    public static func refusal(_ d: Data) -> String? {
        guard let (w, h) = dimensions(d) else { return "received image is not a PNG, ignored" }
        if w == 0 || h == 0 { return "received PNG has an empty size, ignored" }
        if w > maxPixels || h > maxPixels || w * h > maxPixels { return "received PNG is too large (\(w)x\(h) > \(maxPixels >> 20) Mpx), ignored" }
        return nil
    }
}

public enum ClipboardPasteboard {
    public static let transientType = NSPasteboard.PasteboardType("org.nspasteboard.TransientType")
    public static let autoGeneratedType = NSPasteboard.PasteboardType("org.nspasteboard.AutoGeneratedType")
    public static let concealedType = NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType")

    /// Files copied on another computer (`PastePromise`). Glide never sends them on, and looking at their paths would
    /// fetch the names.
    public static let promisedType = NSPasteboard.PasteboardType("dev.getglide.promised-files")

    /// Sender rules: skip transient/auto-generated, and concealed (passwords) unless
    /// `syncConcealed`; copied files (only with `files`: the viewer can paste them); non-empty text
    /// wins, with its formatting if `formats` (`ClipboardData.caps…`) asks for that; else PNG; else TIFF.
    /// nil when the pasteboard changed while being read (types and data could then come from
    /// different copies, e.g. a password copied in between): the next poll reads the new copy.
    public static func read(_ pb: NSPasteboard, syncConcealed: Bool = false, files: Bool = false, formats: UInt32 = 0) -> PasteboardContent? {
        let marker = pb.changeCount
        guard let types = pb.types else { return nil }
        if types.contains(promisedType) { return .skipped("files copied on another computer, not sent") }
        let privateItem = types.contains(concealedType) || types.contains(transientType)
        if types.contains(autoGeneratedType) || (privateItem && !syncConcealed) { return .skipped("private or auto-generated content, not sent") }
        let content: PasteboardContent?
        if types.isEmpty { content = .clear } else { content = readOnce(pb, types: types, files: files, formats: privateItem ? 0 : formats) }
        guard let content, pb.changeCount == marker else { return nil }
        return privateItem ? .concealed(content) : content
    }

    private static func readOnce(_ pb: NSPasteboard, types: [NSPasteboard.PasteboardType], files: Bool, formats: UInt32) -> PasteboardContent? {
        if files, types.contains(.fileURL) {
            // Finder also puts the names there as text. A file with an image and no text is an
            // image some app copied (a screenshot tool): that syncs as an image.
            let image = types.contains(.png) || types.contains(.tiff)
            if !image || !(pb.string(forType: .string) ?? "").isEmpty {
                let urls = (pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
                if !urls.isEmpty { return .files(urls) }
            }
        }
        if let s = pb.string(forType: .string), !s.isEmpty {
            var f = FormattedText(text: ClipboardText.toWire(s))
            guard FormattedText.isWanted(f.text, formats: formats) else { return .text(f.text) }
            if formats & ClipboardData.capsHTML != 0 { f.html = pb.data(forType: .html) }
            if formats & ClipboardData.capsRTF != 0 { f.rtf = pb.data(forType: .rtf) }
            if f.look == nil { return .text(f.text) }
            if formats & ClipboardData.capsPNG != 0, types.contains(.png) { f.png = pb.data(forType: .png) }
            return .formatted(f)
        }
        if let p = pb.data(forType: .png) { return .png(p) }
        if let t = pb.data(forType: .tiff) { return .tiff(t) }
        return nil
    }

    /// Validate a received clipboard, clean its formatted text and render TIFF for apps that only read TIFF (call off the
    /// main thread). An invalid PNG is dropped (the text, if any, is kept).
    public static func prepare(_ received: ClipboardData) -> Result<(ClipboardData, tiff: Data?), ClipboardRefusal> {
        if received.payloadBytes > ClipboardData.maxBytes {
            return .failure(.init("ignoring oversized clipboard (\(clipboardSize(received.payloadBytes)))"))
        }
        var c = received.cleaned
        guard let png = c.png else {
            return c.text == nil && c.privacy != .clear ? .failure(.init("empty clipboard message ignored")) : .success((c, nil))
        }
        // Check signature + IHDR size before any decoder sees the bytes.
        if let why = ClipboardPNG.refusal(png) {
            guard c.text != nil else { return .failure(.init(why)) }
            c.png = nil
            return .success((c, nil))
        }
        if let (w, h) = ClipboardPNG.dimensions(png), w * h > 16 << 20 { return .success((c, nil)) }
        guard let rep = NSBitmapImageRep(data: png) else {
            guard c.text != nil else { return .failure(.init("received image is not a valid PNG, ignored")) }
            c.png = nil
            return .success((c, nil))
        }
        return .success((c, rep.tiffRepresentation))
    }

    /// Replace the pasteboard's contents. Returns the changeCount after the write (the echo
    /// marker), or nil if nothing was written (a concealed item that can't carry its marker is
    /// never written unmarked; the pasteboard is left as it was).
    @discardableResult
    public static func write(_ c: ClipboardData, tiff: Data?, to pb: NSPasteboard) -> Int? {
        let item = NSPasteboardItem()
        if c.privacy == .concealed, !item.setData(Data(), forType: concealedType) { return nil }
        if let rtf = c.rtf { item.setData(rtf, forType: .rtf) }  // the richest first
        if let html = c.html { item.setData(ClipboardFormatted.document(html), forType: .html) }
        if let t = c.text { item.setString(t, forType: .string) }
        if let png = c.png {
            item.setData(png, forType: .png)
            if let tiff { item.setData(tiff, forType: .tiff) }
        }
        pb.clearContents()
        if c.privacy != .clear { pb.writeObjects([item]) }
        return pb.changeCount
    }
}

/// "123 bytes" / "4.2 MiB".
public func clipboardSize(_ n: Int) -> String {
    n >= 1 << 20 ? String(format: "%.1f MiB", Double(n) / 1_048_576) : "\(n) bytes"
}

public extension ClipboardData {
    /// Log summary without the content itself (it may be a password).
    var summary: String {
        var parts: [String] = []
        if let t = text { parts.append("text \(clipboardSize(t.utf8.count))") }
        if let p = png { parts.append("png \(clipboardSize(p.count))") }
        if let h = html { parts.append("html \(clipboardSize(h.utf8.count))") }
        if let r = rtf { parts.append("rtf \(clipboardSize(r.count))") }
        return (parts.isEmpty ? "empty" : parts.joined(separator: " + ")) + " (seq \(seq))"
    }
}
