import Foundation

public enum Codec: UInt8, Sendable { case hevc = 1, h264 = 2 }
public enum Chroma: UInt8, Sendable { case yuv420 = 0, yuv444 = 1 }
public enum StreamMode: UInt8 { case fast = 0, sharp = 1, hybrid = 2 }

/// Changed region of a base-layer frame, in encoded pixels.
public struct FrameRect: Equatable, Sendable {
    public var x, y, w, h: UInt16
    public init(x: UInt16, y: UInt16, w: UInt16, h: UInt16) { self.x = x; self.y = y; self.w = w; self.h = h }
}

public struct CodecCaps: OptionSet, Sendable {
    public let rawValue: UInt32
    public init(rawValue: UInt32) { self.rawValue = rawValue }
    public static let hevc420 = CodecCaps(rawValue: 1 << 0)
    public static let hevc444 = CodecCaps(rawValue: 1 << 1)
    public static let h264 = CodecCaps(rawValue: 1 << 2)
    /// ClientHello bits 14–15: 0 unknown, 1 ANSI, 2 ISO, 3 JIS.
    public var viewerKeyboardType: UInt32? {
        let layout = (rawValue >> 14) & 3
        return layout == 0 ? nil : 39 + layout
    }
    /// Clipboard privacy metadata: concealed items and guarded clears (PROTOCOL.md §5, step 4).
    public static let clipboardPrivacy = CodecCaps(rawValue: 1 << 16)
    /// Bits 0-7: video codecs. Bits 8+: non-video features.
    public static let codecMask = CodecCaps(rawValue: 0xFF)
    /// Clipboard sync (PROTOCOL.md §5).
    public static let clipboard = CodecCaps(rawValue: 1 << 8)
    /// Viewer plays PCM s16le audio (§3.2).
    public static let audioPCM = CodecCaps(rawValue: 1 << 9)
    /// Also codec 2, Opus (§3.2); only together with `audioPCM`.
    public static let audioOpus = CodecCaps(rawValue: 1 << 10)
    /// File transfer, both directions (§6).
    public static let files = CodecCaps(rawValue: 1 << 11)
    /// Display selection: DisplayList / DisplayChanged / SelectDisplay (§3.5).
    public static let displays = CodecCaps(rawValue: 1 << 13)
    /// Every display at once (§13). Means nothing without `displays`.
    public static let streams = CodecCaps(rawValue: 1 << 29)
    /// Session-only matching of a specific display to a window (§3.3). Requires displays.
    public static let displayMatch = CodecCaps(rawValue: 1 << 30)
    /// Input extensions: the viewer understands InputCaps and sends §3.6 messages.
    public static let inputExt = CodecCaps(rawValue: 1 << 12)
    /// Security-key forwarding (§7): the viewer understands SkCaps and the channel messages.
    public static let securityKeys = CodecCaps(rawValue: 1 << 17)
    /// Pasting files copied on the Mac (§6.7). Means nothing without `clipboard` and `files`.
    public static let fileClip = CodecCaps(rawValue: 1 << 20)
    /// The viewer understands HostState (§3.7).
    public static let hostState = CodecCaps(rawValue: 1 << 21)
    /// The viewer announces files copied on its Mac, to paste on the host (§6.8). Means nothing
    /// without `clipboard` and `files`.
    public static let viewerFileClip = CodecCaps(rawValue: 1 << 22)
    /// The viewer can show a PC's administrator prompts and lock screen (§10). `SecureScreensRelease` decides.
    public static let secureScreens = CodecCaps(rawValue: 1 << 23)
    /// The viewer sends `ClipboardSwitch` (§5). Where a negotiation asks for `clipboard`, this does
    /// too; `clipboard` then says whether sync starts on.
    public static let clipboardSwitch = CodecCaps(rawValue: 1 << 24)
    /// Power commands, waking and the privacy screen (§12).
    public static let power = CodecCaps(rawValue: 1 << 25)
    /// USB redirection (§8): the viewer understands UsbCaps and the device-channel messages.
    public static let usb = CodecCaps(rawValue: 1 << 18)
    /// Game controllers (§11): the viewer understands PadCaps and the other messages.
    public static let gamepads = CodecCaps(rawValue: 1 << 26)
    /// Touch and pen (§3.10). Set together with `inputExt`.
    public static let pointerInput = CodecCaps(rawValue: 1 << 28)
    /// The viewer has a microphone that programs on the host could use (§14).
    public static let microphone = CodecCaps(rawValue: 1 << 27)
}

/// InputCaps flags (PROTOCOL.md §3.6): which input-extension messages the host accepts.
public struct InputCaps: OptionSet, Sendable {
    public let rawValue: UInt32
    public init(rawValue: UInt32) { self.rawValue = rawValue }
    public static let scroll = InputCaps(rawValue: 1 << 0)
    public static let relative = InputCaps(rawValue: 1 << 1)
    public static let locks = InputCaps(rawValue: 1 << 2)
    public static let consumer = InputCaps(rawValue: 1 << 3)
    public static let text = InputCaps(rawValue: 1 << 4)
    /// Only to viewers with `CodecCaps.pointerInput` (§3.10).
    public static let touch = InputCaps(rawValue: 1 << 5)
    public static let pen = InputCaps(rawValue: 1 << 6)
    public static let all: InputCaps = [.scroll, .relative, .locks, .consumer, .text]

    /// What this Mac's host takes from a viewer: there is no way to inject touch on a Mac.
    public static func macHost(_ viewer: CodecCaps) -> InputCaps { viewer.contains(.pointerInput) ? all.union(.pen) : all }
}

/// `0x19` KeyExtra bodies (§3.6).
public enum KeyExtra: Equatable, Sendable {
    /// Lock-key state: bit0 Caps Lock, bit1 Num Lock, bit2 Scroll Lock.
    case lockState(UInt8)
    /// HID Consumer page (0x0C) usage.
    case consumerKey(usage: UInt16, down: Bool)
    /// Typed text, whatever the host's keyboard layout.
    case text(InputText)
    /// A kind this host doesn't know: ignored.
    case unknown(kind: UInt8)

    public static let capsLock: UInt8 = 1, numLock: UInt8 = 2, scrollLock: UInt8 = 4
}

/// The text of a `KeyExtra` Text (§3.6): 1 to 256 bytes that may be typed on a host. Like keys, it is never
/// logged: its description doesn't show it.
public struct InputText: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    public static let maxBytes = 256
    public let string: String

    /// nil: empty, too long, or it holds a character that isn't text (`allows`).
    public init?(_ s: String) {
        guard !s.isEmpty, s.utf8.count <= Self.maxBytes, s.unicodeScalars.allSatisfy(Self.allows) else { return nil }
        string = s
    }

    /// Not text: control characters (Enter, Tab, Backspace and Esc are keys), line and paragraph separators, and
    /// the private characters from U+F700, which macOS uses for arrow and function keys.
    public static func allows(_ c: Unicode.Scalar) -> Bool {
        switch c.value {
        case 0..<0x20, 0x7F..<0xA0, 0x2028, 0x2029, 0xF700...0xF8FF: return false
        default: return true
        }
    }

    /// `s` in pieces that fit, without what `allows` refuses. A character made of several code points stays
    /// whole, unless it alone is too long.
    public static func pieces(_ s: String) -> [InputText] {
        var out: [InputText] = [], piece = ""
        func flush() {
            if let t = InputText(piece) { out.append(t) }
            piece = ""
        }
        for c in s {
            let scalars = c.unicodeScalars.filter(allows)
            if piece.utf8.count + String(String.UnicodeScalarView(scalars)).utf8.count > maxBytes { flush() }
            for u in scalars {
                if piece.utf8.count + UTF8.width(u) > maxBytes { flush() }
                piece.unicodeScalars.append(u)
            }
        }
        flush()
        return out
    }

    public var description: String { "text" }
    public var debugDescription: String { "text" }
    public var customMirror: Mirror { Mirror(self, children: []) }
}

/// One file of a FileOffer (PROTOCOL.md §6). `path` is '/'-separated and relative; receivers sanitize it.
public struct FileEntry: Equatable, Sendable {
    public var path: String
    public var size: UInt64
    /// Modification time, ms since the Unix epoch (0 = unknown).
    public var mtimeMs: Int64
    public init(path: String, size: UInt64, mtimeMs: Int64) { self.path = path; self.size = size; self.mtimeMs = mtimeMs }
}

/// File-transfer messages (§6, types 0x70-0x7F), carried by both ClientMessage and HostMessage.
public enum FileMessage: Equatable, Sendable {
    /// 0x70 H->C. `flags`: FileMessage.capsReceive | capsSend.
    case caps(flags: UInt32, maxTotalBytes: UInt64, maxFiles: UInt32)
    case offer(id: UInt32, totalBytes: UInt64, files: [FileEntry])
    /// status 0 = accepted, else a decline reason (FileStatus).
    case answer(id: UInt32, status: UInt8, detail: String)
    case chunk(id: UInt32, index: UInt32, offset: UInt64, data: Data)
    case end(id: UInt32, index: UInt32, sha256: Data)
    case ack(id: UInt32, bytes: UInt64)
    case cancel(id: UInt32, reason: UInt8, detail: String)
    case done(id: UInt32, files: UInt32)
    /// 0x78 C->H: send the files on the pasteboard.
    case pull
    /// 0x79 H->C: 0 = an offer follows.
    case pullResult(status: UInt8, detail: String)
    /// 0x7A H->C (§6.7): the pasteboard holds `items` copied files and folders (0 = no longer).
    case clip(clip: UInt32, items: UInt32)
    /// 0x7B C->H: which files are those?
    case clipList(clip: UInt32)
    /// 0x7C H->C: `files` is empty unless `status` is 0.
    case clipListing(clip: UInt32, status: UInt8, detail: String, totalBytes: UInt64, files: [FileEntry])
    /// 0x7D C->H: send the listed files from index `first` on, as transfer `id`. `offset`: where in that file to start,
    /// only after `capsPasteResume`.
    case clipFetch(id: UInt32, clip: UInt32, first: UInt32, offset: UInt64 = 0)
    /// 0x7E C->H (§6.9): go on with transfer `id`, whose offer had this SHA-256.
    case resume(id: UInt32, offer: Data, index: UInt32, offset: UInt64)
    /// 0x7F H->C: status 0 = it goes on, at this position.
    case resumeAt(id: UInt32, status: UInt8, detail: String, index: UInt32, offset: UInt64)

    public static let capsReceive: UInt32 = 1 << 0
    public static let capsSend: UInt32 = 1 << 1
    /// The host announces copied files (§6.7).
    public static let capsClip: UInt32 = 1 << 2
    /// The host can paste the viewer's copied files (§6.8).
    public static let capsPaste: UInt32 = 1 << 3
    /// The host goes on with transfers after a lost connection (§6.9).
    public static let capsResume: UInt32 = 1 << 4
    /// The viewer may look through the host's files (§15).
    public static let capsFolders: UInt32 = 1 << 5
    /// The host knows how pastes of copied files go on after a lost connection (§6.9).
    public static let capsPasteResume: UInt32 = 1 << 6
    /// Largest FileChunk payload.
    public static let chunkMax = 256 * 1024
    /// A sender keeps at most this many chunk bytes unacknowledged (protocol maximum).
    public static let window: UInt64 = 1 << 20
    /// The window Glide's senders use: ≤ 512 KiB of file data ahead of a video frame / input
    /// event anywhere in the pipe (~4 ms at 1 Gbit/s).
    public static let sendWindow: UInt64 = 512 << 10
    /// Unwritten chunk bytes a receiver tolerates before cancelling (sender ignored the window).
    public static let receiveQueueMax: UInt64 = 4 << 20
    /// Host-chosen transfer ids have bit 31 set.
    public static let hostIdBit: UInt32 = 0x8000_0000
    /// Fetches of copied files (§6.7): the viewer picks ids with bits 31 and 30 set.
    public static let fetchIdBits: UInt32 = 0xC000_0000
    public static func isFetchId(_ id: UInt32) -> Bool { id > fetchIdBits }
    /// The same the other way round (§6.8): the host picks ids with bit 30 set and bit 31 clear.
    public static let hostFetchIdBit: UInt32 = 0x4000_0000
    public static func isHostFetchId(_ id: UInt32) -> Bool { id > hostFetchIdBit && id < hostIdBit }

    private static func writeEntries(_ files: [FileEntry], _ w: inout ByteWriter) {
        w.u32(UInt32(files.count))
        for f in files { w.str(f.path); w.u64(f.size); w.u64(UInt64(bitPattern: f.mtimeMs)) }
    }

    private static func entriesSize(_ files: [FileEntry]) -> Int { files.reduce(4) { $0 + 18 + min($1.path.utf8.count, Int(UInt16.max)) } }

    private static func readEntries(_ r: inout ByteReader) throws -> [FileEntry] {
        let n = Int(try r.u32())
        // Each entry is at least 18 bytes: don't trust `n` for the allocation.
        guard n <= r.remaining / 18 else { throw WireError.truncated }
        var files: [FileEntry] = []
        files.reserveCapacity(n)
        for _ in 0..<n {
            let p = try r.str()  // invalid UTF-8 is replaced (U+FFFD), never fatal
            files.append(FileEntry(path: p, size: try r.u64(), mtimeMs: Int64(bitPattern: try r.u64())))
        }
        return files
    }

    func write(_ w: inout ByteWriter) {
        switch self {
        case let .caps(f, t, n): w.u8(0x70); w.u32(f); w.u64(t); w.u32(n)
        case let .offer(id, total, files):
            w.u8(0x71); w.u32(id); w.u64(total); Self.writeEntries(files, &w)
        case let .answer(id, st, d): w.u8(0x72); w.u32(id); w.u8(st); w.str(d)
        case let .chunk(id, idx, off, data): w.u8(0x73); w.u32(id); w.u32(idx); w.u64(off); w.bytes(data)
        case let .end(id, idx, sha): w.u8(0x74); w.u32(id); w.u32(idx); w.bytes(sha)
        case let .ack(id, n): w.u8(0x75); w.u32(id); w.u64(n)
        case let .cancel(id, r, d): w.u8(0x76); w.u32(id); w.u8(r); w.str(d)
        case let .done(id, n): w.u8(0x77); w.u32(id); w.u32(n)
        case .pull: w.u8(0x78)
        case let .pullResult(st, d): w.u8(0x79); w.u8(st); w.str(d)
        case let .clip(clip, items): w.u8(0x7A); w.u32(clip); w.u32(items)
        case let .clipList(clip): w.u8(0x7B); w.u32(clip)
        case let .clipListing(clip, st, d, total, files):
            w.u8(0x7C); w.u32(clip); w.u8(st); w.str(d); w.u64(total); Self.writeEntries(files, &w)
        case let .clipFetch(id, clip, first, offset):
            w.u8(0x7D); w.u32(id); w.u32(clip); w.u32(first)
            if offset > 0 { w.u64(offset) }
        case let .resume(id, offer, idx, off): w.u8(0x7E); w.u32(id); w.bytes(offer); w.u32(idx); w.u64(off)
        case let .resumeAt(id, st, d, idx, off): w.u8(0x7F); w.u32(id); w.u8(st); w.str(d); w.u32(idx); w.u64(off)
        }
    }

    public var encoded: Data {
        let cap: Int
        switch self {
        case .caps: cap = 17
        case let .offer(_, _, files): cap = 13 + Self.entriesSize(files)
        case let .answer(_, _, d): cap = 8 + min(d.utf8.count, Int(UInt16.max))
        case let .chunk(_, _, _, data): cap = 17 + data.count
        case let .end(_, _, sha): cap = 9 + sha.count
        case .ack: cap = 13
        case let .cancel(_, _, d): cap = 8 + min(d.utf8.count, Int(UInt16.max))
        case .done: cap = 9
        case .pull: cap = 1
        case let .pullResult(_, d): cap = 4 + min(d.utf8.count, Int(UInt16.max))
        case .clip: cap = 9
        case .clipList: cap = 5
        case let .clipListing(_, _, d, _, files): cap = 16 + min(d.utf8.count, Int(UInt16.max)) + Self.entriesSize(files)
        case .clipFetch: cap = 21
        case let .resume(_, offer, _, _): cap = 17 + offer.count
        case let .resumeAt(_, _, d, _, _): cap = 20 + min(d.utf8.count, Int(UInt16.max))
        }
        var w = ByteWriter(capacity: cap)
        write(&w)
        return w.data
    }

    static func read(type t: UInt8, _ r: inout ByteReader) throws -> FileMessage {
        switch t {
        case 0x70: return .caps(flags: try r.u32(), maxTotalBytes: try r.u64(), maxFiles: try r.u32())
        case 0x71:
            let id = try r.u32(), total = try r.u64()
            return .offer(id: id, totalBytes: total, files: try readEntries(&r))
        case 0x72: return .answer(id: try r.u32(), status: try r.u8(), detail: try r.str())
        case 0x73: return .chunk(id: try r.u32(), index: try r.u32(), offset: try r.u64(), data: r.restSlice())
        case 0x74: return .end(id: try r.u32(), index: try r.u32(), sha256: try r.bytes(32))
        case 0x75: return .ack(id: try r.u32(), bytes: try r.u64())
        case 0x76: return .cancel(id: try r.u32(), reason: try r.u8(), detail: try r.str())
        case 0x77: return .done(id: try r.u32(), files: try r.u32())
        case 0x78: return .pull
        case 0x79: return .pullResult(status: try r.u8(), detail: try r.str())
        case 0x7A: return .clip(clip: try r.u32(), items: try r.u32())
        case 0x7B: return .clipList(clip: try r.u32())
        case 0x7C:
            let clip = try r.u32(), status = try r.u8(), detail = try r.str(), total = try r.u64()
            return .clipListing(clip: clip, status: status, detail: detail, totalBytes: total, files: try readEntries(&r))
        case 0x7D: return .clipFetch(id: try r.u32(), clip: try r.u32(), first: try r.u32(), offset: r.remaining > 0 ? try r.u64() : 0)
        case 0x7E: return .resume(id: try r.u32(), offer: try r.bytes(32), index: try r.u32(), offset: try r.u64())
        case 0x7F: return .resumeAt(id: try r.u32(), status: try r.u8(), detail: try r.str(), index: try r.u32(), offset: try r.u64())
        default: throw WireError.unknownMessage(t)
        }
    }

    public static func decode(_ d: Data) throws -> FileMessage {
        var r = ByteReader(d)
        let t = try r.u8()
        return try read(type: t, &r)
    }
}

/// One thing in a folder of the host (§15).
public struct FolderEntry: Equatable, Sendable {
    public enum Kind: UInt8, Sendable {
        case folder = 0, file = 1, linkToFolder = 2, linkToFile = 3
        /// Shown, but nothing can be done with it. Also every kind of a later version.
        case other = 4
        /// One of the places to start from.
        case start = 5
    }

    /// The host's number for it, on this connection only.
    public var id: UInt32
    public var kind: Kind
    public var size: UInt64
    /// Modification time, ms since the Unix epoch (0 = unknown).
    public var mtimeMs: Int64
    /// For showing only: the viewer never sends it back.
    public var name: String

    public init(id: UInt32, kind: Kind, size: UInt64, mtimeMs: Int64, name: String) {
        self.id = id; self.kind = kind; self.size = size; self.mtimeMs = mtimeMs; self.name = name
    }

    /// With the name that it would get on this Mac, so that a person sees exactly what a download saves: the host's can
    /// hide what kind of file it is. A place to start from is never saved, and keeps its "C:".
    var named: FolderEntry {
        var e = self
        e.name = kind == .start ? LogText.oneLine(name, max: 200) : FileNames.sanitizeComponent(name)
        return e
    }
}

/// Looking through the host's files (PROTOCOL.md §15). `request` is the viewer's number for its question, which the
/// answers repeat.
public enum FolderMessage: Equatable, Sendable {
    /// 0xF0 C->H: what is in `folder` (`start`: the places to start from)?
    case open(request: UInt32, folder: UInt32, flags: UInt8)
    /// 0xF1 H->C: a part of the answer. The last one has `more` false.
    case listing(request: UInt32, status: UInt8, detail: String, more: Bool, entries: [FolderEntry])
    /// 0xF2 C->H: send these files and folders.
    case get(request: UInt32, ids: [UInt32])
    /// 0xF3 H->C: the answer to `get` (`id`: the transfer that follows), `put` and `new` (`id`: the new folder).
    case result(request: UInt32, status: UInt8, detail: String, id: UInt32)
    /// 0xF4 C->H: the offer with the id `transfer`, which follows, goes into `folder`.
    case put(request: UInt32, folder: UInt32, transfer: UInt32)
    /// 0xF5 C->H: make a folder in `folder`.
    case new(request: UInt32, folder: UInt32, name: String)

    public static let start: UInt32 = 0
    /// `open`: hidden files too.
    public static let hidden: UInt8 = 1 << 0

    public var encoded: Data {
        var w = ByteWriter(capacity: 32)
        switch self {
        case let .open(rq, folder, flags): w.u8(0xF0); w.u32(rq); w.u32(folder); w.u8(flags)
        case let .listing(rq, st, d, more, entries):
            let e = entries.prefix(Int(UInt16.max))
            w.u8(0xF1); w.u32(rq); w.u8(st); w.str(d); w.u8(more ? 1 : 0); w.u16(UInt16(e.count))
            for x in e { w.u32(x.id); w.u8(x.kind.rawValue); w.u64(x.size); w.u64(UInt64(bitPattern: x.mtimeMs)); w.str(x.name) }
        case let .get(rq, ids):
            let i = ids.prefix(Int(UInt16.max))
            w.u8(0xF2); w.u32(rq); w.u16(UInt16(i.count))
            for x in i { w.u32(x) }
        case let .result(rq, st, d, id): w.u8(0xF3); w.u32(rq); w.u8(st); w.str(d); w.u32(id)
        case let .put(rq, folder, transfer): w.u8(0xF4); w.u32(rq); w.u32(folder); w.u32(transfer)
        case let .new(rq, folder, name): w.u8(0xF5); w.u32(rq); w.u32(folder); w.str(name)
        }
        return w.data
    }

    static func read(type t: UInt8, _ r: inout ByteReader) throws -> FolderMessage {
        switch t {
        case 0xF0: return .open(request: try r.u32(), folder: try r.u32(), flags: try r.u8())
        case 0xF1:
            let rq = try r.u32(), st = try r.u8(), d = try r.str(), more = try r.u8() != 0, n = Int(try r.u16())
            // Each entry is at least 23 bytes: don't trust `n` for the allocation.
            guard n <= r.remaining / 23 else { throw WireError.truncated }
            var entries: [FolderEntry] = []
            entries.reserveCapacity(n)
            for _ in 0..<n {
                let id = try r.u32(), kind = FolderEntry.Kind(rawValue: try r.u8()) ?? .other
                entries.append(FolderEntry(id: id, kind: kind, size: try r.u64(), mtimeMs: Int64(bitPattern: try r.u64()), name: try r.str()))
            }
            return .listing(request: rq, status: st, detail: d, more: more, entries: entries)
        case 0xF2:
            let rq = try r.u32(), n = Int(try r.u16())
            guard n <= r.remaining / 4 else { throw WireError.truncated }
            return .get(request: rq, ids: try (0..<n).map { _ in try r.u32() })
        case 0xF3: return .result(request: try r.u32(), status: try r.u8(), detail: try r.str(), id: try r.u32())
        case 0xF4: return .put(request: try r.u32(), folder: try r.u32(), transfer: try r.u32())
        case 0xF5: return .new(request: try r.u32(), folder: try r.u32(), name: try r.str())
        default: throw WireError.unknownMessage(t)
        }
    }
}

/// One clipboard snapshot (PROTOCOL.md §5): `u32 seq`, `u8 count`, count x (`u8 format`, `u32 len`, bytes).
public struct ClipboardData: Equatable, Sendable {
    public static let formatText: UInt8 = 1
    public static let formatPNG: UInt8 = 2
    /// An HTML fragment and an RTF document (§5.1), next to the text.
    public static let formatHTML: UInt8 = 4
    public static let formatRTF: UInt8 = 5
    /// `ClipboardCaps.formats` and `ClipboardTakes.formats` bits.
    public static let capsText: UInt32 = 1 << 0
    public static let capsPNG: UInt32 = 1 << 1
    public static let capsPrivacy: UInt32 = 1 << 2
    /// The host follows `ClipboardSwitch`. Only to viewers with `CodecCaps.clipboardSwitch`.
    public static let capsSwitch: UInt32 = 1 << 3
    public static let capsHTML: UInt32 = 1 << 4
    public static let capsRTF: UInt32 = 1 << 5
    /// Formatted text (§5.1). Who takes any of it also takes a picture next to a text.
    public static let capsFormatted: UInt32 = capsHTML | capsRTF
    public enum Privacy: UInt8, Sendable { case ordinary = 0, concealed = 1, clear = 2 }
    public var privacy: Privacy
    /// Max total item payload (CLIPBOARD_MAX).
    public static let maxBytes = 16 * 1024 * 1024

    public var seq: UInt32
    /// UTF-8 text with LF line endings.
    public var text: String?
    /// A complete PNG file.
    public var png: Data?
    /// §5.1: an HTML fragment and an RTF document, only next to `text`. As they came: `cleaned` cleans them.
    public var html: String?
    public var rtf: Data?

    public init(seq: UInt32 = 0, text: String? = nil, png: Data? = nil, html: String? = nil, rtf: Data? = nil, privacy: Privacy = .ordinary) {
        self.privacy = privacy
        self.seq = seq; self.text = text; self.png = png; self.html = html; self.rtf = rtf
    }

    public var isFormatted: Bool { html != nil || rtf != nil }
    /// Sum of item payload lengths (what the 16 MiB limit applies to).
    public var payloadBytes: Int { (text?.utf8.count ?? 0) + (png?.count ?? 0) + (html?.utf8.count ?? 0) + (rtf?.count ?? 0) }
    private var items: Int { (text != nil ? 1 : 0) + (png != nil ? 1 : 0) + (html != nil ? 1 : 0) + (rtf != nil ? 1 : 0) }

    /// Exact wire byte length of this ClipboardData payload (without the 1-byte message type).
    var encodedSize: Int {
        5 + (privacy == .ordinary ? 0 : 6) + 5 * items + payloadBytes
    }

    func write(_ w: inout ByteWriter) {
        w.u32(seq)
        w.u8(UInt8(items + (privacy == .ordinary ? 0 : 1)))
        if let text { w.u8(Self.formatText); w.u32(UInt32(text.utf8.count)); w.utf8(text) }
        if let png { w.u8(Self.formatPNG); w.u32(UInt32(png.count)); w.bytes(png) }
        if let html { w.u8(Self.formatHTML); w.u32(UInt32(html.utf8.count)); w.utf8(html) }
        if let rtf { w.u8(Self.formatRTF); w.u32(UInt32(rtf.count)); w.bytes(rtf) }
        if privacy != .ordinary { w.u8(3); w.u32(1); w.u8(privacy.rawValue) }
    }

    static func read(_ r: inout ByteReader) throws -> ClipboardData {
        var c = ClipboardData(seq: try r.u32())
        let n = try r.u8()
        for _ in 0..<n {
            let fmt = try r.u8(), len = Int(try r.u32())
            let b = try r.bytes(len)
            switch fmt {
            case 3:
                guard c.privacy == .ordinary, b.count == 1, let value = b.first,
                      let privacy = Privacy(rawValue: value), privacy != .ordinary,
                      privacy != .clear || n == 1 else { throw WireError.malformed("clipboard privacy") }
                c.privacy = privacy
            case formatText where c.text == nil: c.text = String(decoding: b, as: UTF8.self)
            case formatPNG where c.png == nil: c.png = b
            case formatHTML where c.html == nil: c.html = String(decoding: b, as: UTF8.self)
            case formatRTF where c.rtf == nil: c.rtf = b
            default: break  // unknown format or duplicate: skip
            }
        }
        return c
    }
}

public struct VideoConfig: Equatable, Sendable {
    public var width: UInt16
    public var height: UInt16
    public var codec: Codec
    public var chroma: Chroma
    public var color: UInt8 = 0
    public var scale: Float

    public init(width: UInt16, height: UInt16, codec: Codec, chroma: Chroma, color: UInt8 = 0, scale: Float) {
        self.width = width; self.height = height; self.codec = codec; self.chroma = chroma; self.color = color; self.scale = scale
    }

    func write(_ w: inout ByteWriter) {
        w.u16(width); w.u16(height); w.u8(codec.rawValue); w.u8(chroma.rawValue); w.u8(color); w.f32(scale)
    }

    static func read(_ r: inout ByteReader) throws -> VideoConfig {
        let w = try r.u16(), h = try r.u16()
        let codec = try r.u8(), chroma = try r.u8()
        guard let c = Codec(rawValue: codec), let ch = Chroma(rawValue: chroma) else {
            throw WireError.malformed("unsupported video codec \(codec) or chroma \(chroma)")
        }
        let color = try r.u8()
        return VideoConfig(width: w, height: h, codec: c, chroma: ch, color: color, scale: try r.f32())
    }
}

/// "Unknown" marker for FrameTiming / LatencyReport fields (PROTOCOL.md §3.4).
public let timingUnknown: UInt32 = .max

/// `FrameTiming` (0x81, §3.4): host pipeline stamps of one VideoFrame, as µs after `captureUs`.
public struct FrameTiming: Equatable, Sendable {
    public var frameId: UInt32
    public var captureUs: UInt64
    public var flags: UInt8
    public var callback: UInt32, submit: UInt32, encoded: UInt32, enqueued: UInt32, sent: UInt32

    public init(frameId: UInt32, captureUs: UInt64, flags: UInt8, callback: UInt32 = timingUnknown, submit: UInt32 = timingUnknown,
                encoded: UInt32 = timingUnknown, enqueued: UInt32 = timingUnknown, sent: UInt32 = timingUnknown) {
        self.frameId = frameId; self.captureUs = captureUs; self.flags = flags
        self.callback = callback; self.submit = submit; self.encoded = encoded; self.enqueued = enqueued; self.sent = sent
    }

    /// Offset of absolute host time `t` (µs) after the capture, or `timingUnknown`.
    public static func delta(_ t: UInt64?, from cap: UInt64) -> UInt32 {
        guard let t else { return timingUnknown }
        return t <= cap ? 0 : UInt32(min(t - cap, UInt64(timingUnknown - 1)))
    }

    func write(_ w: inout ByteWriter) {
        w.u32(frameId); w.u64(captureUs); w.u8(flags)
        w.u32(callback); w.u32(submit); w.u32(encoded); w.u32(enqueued); w.u32(sent)
    }

    static func read(_ r: inout ByteReader) throws -> FrameTiming {
        FrameTiming(frameId: try r.u32(), captureUs: try r.u64(), flags: try r.u8(), callback: try r.u32(), submit: try r.u32(),
                    encoded: try r.u32(), enqueued: try r.u32(), sent: try r.u32())
    }
}

/// `LatencyReport` (0x82, §3.4): the viewer's p50 breakdown (µs) over its last ~2 s.
public struct LatencyReport: Equatable, Sendable {
    public var samples: UInt16
    /// bit0: `totalUs` ends at scan-out (else at the Present call); bit1: ground truth valid.
    public var flags: UInt8
    public var hostUs: UInt32, networkUs: UInt32, queueUs: UInt32, decodeUs: UInt32, renderUs: UInt32, scanoutUs: UInt32, totalUs: UInt32
    public var groundTruthUs: UInt32

    public init(samples: UInt16, flags: UInt8, hostUs: UInt32, networkUs: UInt32, queueUs: UInt32, decodeUs: UInt32, renderUs: UInt32,
                scanoutUs: UInt32, totalUs: UInt32, groundTruthUs: UInt32) {
        self.samples = samples; self.flags = flags; self.hostUs = hostUs; self.networkUs = networkUs; self.queueUs = queueUs
        self.decodeUs = decodeUs; self.renderUs = renderUs; self.scanoutUs = scanoutUs; self.totalUs = totalUs; self.groundTruthUs = groundTruthUs
    }

    /// An all-unknown breakdown clears the host's last report. The sample count and flags are
    /// metadata and do not carry timings.
    public var hasTimingData: Bool {
        hostUs != timingUnknown || networkUs != timingUnknown || queueUs != timingUnknown ||
        decodeUs != timingUnknown || renderUs != timingUnknown || scanoutUs != timingUnknown ||
        totalUs != timingUnknown || groundTruthUs != timingUnknown
    }

    /// One log line, e.g. `n=118 p50 ms: host 11.0 net 1.2 … total(glass) 21.6`.
    public var summary: String {
        func f(_ v: UInt32) -> String { v == timingUnknown ? "-" : String(format: "%.1f", Double(v) / 1000) }
        return "n=\(samples) p50 ms: host \(f(hostUs)) net \(f(networkUs)) queue \(f(queueUs)) decode \(f(decodeUs)) render \(f(renderUs)) scanout \(f(scanoutUs)) total(\(flags & 1 != 0 ? "glass" : "to present")) \(f(totalUs))"
            + (flags & 2 != 0 ? " ground-truth \(f(groundTruthUs))" : "")
    }
}

/// The screen a viewer's window is on, in physical pixels, and its scale in percent (§3.3). 0 = unknown.
public struct ViewerScreen: Equatable, Sendable {
    public let w: UInt16, h: UInt16, scale: UInt16

    /// What is out of its limits counts as unknown.
    public init(w: UInt16, h: UInt16, scale: UInt16) {
        let ok = (320...16384).contains(w) && (200...16384).contains(h)
        self.w = ok ? w : 0
        self.h = ok ? h : 0
        self.scale = (50...500).contains(scale) ? scale : 0
    }
}

/// Client -> Host messages.
public enum ClientMessage {
    case hello(version: UInt16, caps: CodecCaps, viewW: UInt16, viewH: UInt16, mode: StreamMode, maxFps: UInt8, name: String)
    case mouseMove(x: Float, y: Float)
    case mouseButton(button: UInt8, down: Bool)
    case mouseWheel(dx: Float, dy: Float)
    case key(usage: UInt16, down: Bool)
    case releaseAll
    case viewSize(w: UInt16, h: UInt16)
    /// ViewSize with the screen the viewer's window is on, for a PC or Linux host (§3.3).
    case viewSizeOnScreen(w: UInt16, h: UInt16, screen: ViewerScreen)
    case requestKeyframe
    case setMode(mode: StreamMode, bitrateKbps: UInt32, maxFps: UInt8)
    case ping(clientTimeUs: UInt64)
    case clipboard(ClipboardData)
    /// Clipboard sync on (1) or off (0) for this session, only to a host with `capsSwitch` (§5). It
    /// ignores any other value.
    case clipboardSwitch(on: UInt8)
    /// What this viewer takes, as `ClipboardData.caps…` (§5.1), only to a host whose `ClipboardCaps` has
    /// `capsFormatted`.
    case clipboardTakes(formats: UInt32)
    case audioEnable(Bool)
    /// §12.2: a `PowerAction` raw value.
    case powerCommand(action: UInt8)
    /// §12.4: 1 hides the host's screen, 0 shows it. It ignores any other value.
    case privacySwitch(on: UInt8)
    /// Pairing (§2.4): the user compared the codes (true = they match).
    case pairConfirm(Bool)
    case file(FileMessage)
    /// §3.4: `flags` bit0 = send FrameTiming for every VideoFrame.
    case latencyEnable(flags: UInt8)
    case latencyReport(LatencyReport)
    /// Mac display-mode preference for this session (`DisplayModePreference.wireValue`, §3.3).
    case setDisplayPreference(mode: UInt8)
    case matchDisplay(DisplayMatch)
    /// §3.5: stream display `id` (0 = the host's default).
    case selectDisplay(id: UInt32)
    /// §3.6: notches like mouseWheel; `precise` = touchpad / high-resolution wheel.
    case scroll(precise: Bool, dx: Float, dy: Float)
    /// §3.6: relative motion in device counts (pointer-lock mode).
    case mouseDelta(dx: Int16, dy: Int16)
    /// §3.6 `0x19`.
    case keyExtra(KeyExtra)
    /// Fingers and pen (§3.10), only after `InputCaps` said so.
    case touch([TouchContact])
    case pen(PenState)
    /// Game controllers (§11).
    case pad(PadMessage)
    /// §7 (0x90–0x95), only once negotiated; the host's `HostSecurityKeyChannels` ignores the
    /// host-to-viewer types.
    case securityKey(SecurityKeyMessage)
    /// §8 (0xA0–0xA4), only once negotiated; `HostUSBDevices` ignores the host-to-viewer types.
    case usb(USBMessage)
    /// §9 (0xB0–0xB3): the viewer's UdpAnswer and UdpClose (the host ignores the other types from a viewer).
    case udp(UdpPathMessage)
    /// §3.9, only after the host's own `awayServer`.
    case awayServer(AwayServer)
    /// §15 (0xF0–0xF5), only after `FileMessage.capsFolders`.
    case folder(FolderMessage)
    /// §15 (0xF6), in the place of `hello`: only the host's files, without the screen.
    case filesHello(version: UInt16, flags: UInt32, name: String)
    /// §13 (0xE8–0xEF), only to a host that sent StreamCaps.
    case stream(StreamMessage)
    /// §3.2 (AudioCodec, after SoundCaps) and §14 (MicConfig, MicFrame).
    case sound(SoundMessage)

    /// §3.11 (0x49): install the newest Glide on yourself. Only to a host that sent `hostApp`.
    case updateHost

    /// Whether it presses, moves or types something on the host. Every case is named, so that a new message
    /// can't be left out (§10.5: none of these while a secure screen is up). `releaseAll` isn't one: it only
    /// lets go.
    public var isInput: Bool {
        switch self {
        case .mouseMove, .mouseButton, .mouseWheel, .key, .scroll, .mouseDelta, .keyExtra, .touch, .pen, .pad: return true
        case .hello, .releaseAll, .viewSize, .viewSizeOnScreen, .requestKeyframe, .setMode, .ping, .clipboard, .clipboardSwitch, .clipboardTakes, .audioEnable, .pairConfirm, .file,
             .latencyEnable, .latencyReport, .setDisplayPreference, .matchDisplay, .selectDisplay, .securityKey, .usb, .udp, .awayServer, .folder, .filesHello, .powerCommand, .privacySwitch, .sound, .updateHost: return false
        // Input for another display (§13) is input too.
        case let .stream(.data(_, inner)): return (try? ClientMessage.decode(inner))?.isInput ?? true
        case .stream: return false
        }
    }

    public var encoded: Data {
        switch self {
        case let .file(m): return m.encoded
        case let .touch(c): return TouchContact.encode(c)
        case let .pen(p): return p.encoded
        case let .pad(m): return m.encoded
        case .updateHost: return Data([0x49])
        case let .securityKey(m): return m.encoded
        case let .usb(m): return m.encoded
        case let .udp(m): return m.encoded
        case let .awayServer(m): return m.encoded
        case let .folder(m): return m.encoded
        case let .filesHello(version, flags, name):
            var w = ByteWriter(capacity: 9 + min(name.utf8.count, Int(UInt16.max)))
            w.u8(0xF6); w.u16(version); w.u32(flags); w.str(name)
            return w.data
        case let .stream(m): return m.encoded
        case let .sound(m): return m.encoded
        case let .clipboard(c):
            var w = ByteWriter(capacity: 1 + c.encodedSize)
            w.u8(0x50); c.write(&w)
            return w.data
        case let .clipboardSwitch(on): return Data([0x52, on])
        case let .clipboardTakes(formats):
            var w = ByteWriter(capacity: 5)
            w.u8(0x53); w.u32(formats)
            return w.data
        case let .powerCommand(a): return Data([0xD1, a])
        case let .privacySwitch(on): return Data([0xD3, on])
        case let .hello(version, caps, vw, vh, mode, fps, name):
            var w = ByteWriter(capacity: 15 + min(name.utf8.count, Int(UInt16.max)))
            w.u8(0x01); w.u16(version); w.u32(caps.rawValue); w.u16(vw); w.u16(vh); w.u8(mode.rawValue); w.u8(fps); w.str(name)
            return w.data
        case let .mouseMove(x, y):
            var w = ByteWriter(capacity: 9); w.u8(0x10); w.f32(x); w.f32(y); return w.data
        case let .mouseButton(b, d):
            var w = ByteWriter(capacity: 3); w.u8(0x11); w.u8(b); w.u8(d ? 1 : 0); return w.data
        case let .mouseWheel(dx, dy):
            var w = ByteWriter(capacity: 9); w.u8(0x12); w.f32(dx); w.f32(dy); return w.data
        case let .key(u, d):
            var w = ByteWriter(capacity: 4); w.u8(0x13); w.u16(u); w.u8(d ? 1 : 0); return w.data
        case .releaseAll:
            var w = ByteWriter(capacity: 1); w.u8(0x14); return w.data
        case let .viewSize(vw, vh):
            var w = ByteWriter(capacity: 5); w.u8(0x15); w.u16(vw); w.u16(vh); return w.data
        case let .viewSizeOnScreen(vw, vh, s):
            var w = ByteWriter(capacity: 11); w.u8(0x15); w.u16(vw); w.u16(vh); w.u16(s.w); w.u16(s.h); w.u16(s.scale); return w.data
        case .requestKeyframe:
            var w = ByteWriter(capacity: 1); w.u8(0x20); return w.data
        case let .setMode(m, br, fps):
            var w = ByteWriter(capacity: 7); w.u8(0x21); w.u8(m.rawValue); w.u32(br); w.u8(fps); return w.data
        case let .ping(t):
            var w = ByteWriter(capacity: 9); w.u8(0x30); w.u64(t); return w.data
        case let .audioEnable(on):
            var w = ByteWriter(capacity: 2); w.u8(0x62); w.u8(on ? 1 : 0); return w.data
        case let .pairConfirm(ok):
            var w = ByteWriter(capacity: 2); w.u8(0x0A); w.u8(ok ? 1 : 0); return w.data
        case let .latencyEnable(f):
            var w = ByteWriter(capacity: 2); w.u8(0x80); w.u8(f); return w.data
        case let .latencyReport(r):
            var w = ByteWriter(capacity: 36)
            w.u8(0x82); w.u16(r.samples); w.u8(r.flags)
            w.u32(r.hostUs); w.u32(r.networkUs); w.u32(r.queueUs); w.u32(r.decodeUs)
            w.u32(r.renderUs); w.u32(r.scanoutUs); w.u32(r.totalUs); w.u32(r.groundTruthUs)
            return w.data
        case let .setDisplayPreference(m):
            var w = ByteWriter(capacity: 2); w.u8(0x16); w.u8(m); return w.data
        case let .matchDisplay(m):
            var w = ByteWriter(capacity: 15); w.u8(0x16); w.u8(5); m.write(&w); return w.data
        case let .selectDisplay(id):
            var w = ByteWriter(capacity: 5); w.u8(0x1A); w.u32(id); return w.data
        case let .scroll(precise, dx, dy):
            var w = ByteWriter(capacity: 10); w.u8(0x17); w.u8(precise ? 1 : 0); w.f32(dx); w.f32(dy); return w.data
        case let .mouseDelta(dx, dy):
            var w = ByteWriter(capacity: 5); w.u8(0x18); w.u16(UInt16(bitPattern: dx)); w.u16(UInt16(bitPattern: dy)); return w.data
        case let .keyExtra(k):
            var w = ByteWriter(capacity: 8)
            w.u8(0x19)
            switch k {
            case let .lockState(l): w.u8(0); w.u8(l)
            case let .consumerKey(u, d): w.u8(1); w.u16(u); w.u8(d ? 1 : 0)
            case let .text(t): w.u8(2); w.str(t.string)
            case let .unknown(kind): w.u8(kind)
            }
            return w.data
        }
    }

    /// Largest |MouseWheel| or |Scroll| delta accepted (PROTOCOL.md §3).
    public static let maxWheelNotches: Float = 10_000
    /// Largest |MouseMove| coordinate accepted (normalized 0..1; the host clamps what is in range).
    public static let maxMouseCoordinate: Float = 1_000

    /// An input `f32` from the viewer: NaN, ±inf and absurd magnitudes are malformed (§3), so they
    /// never reach float-to-integer conversions in input injection (which trap on them).
    static func inputF32(_ r: inout ByteReader, limit: Float) throws -> Float {
        let v = try r.f32()
        guard v.isFinite, abs(v) <= limit else { throw WireError.malformed("input value \(v) out of range") }
        return v
    }

    public static func decode(_ d: Data) throws -> ClientMessage {
        var r = ByteReader(d)
        let t = try r.u8()
        switch t {
        case 0x01:
            let v = try r.u16(), caps = CodecCaps(rawValue: try r.u32()), vw = try r.u16(), vh = try r.u16()
            let mode = StreamMode(rawValue: try r.u8()) ?? .fast
            return .hello(version: v, caps: caps, viewW: vw, viewH: vh, mode: mode, maxFps: try r.u8(), name: try r.str())
        case 0x10: return .mouseMove(x: try inputF32(&r, limit: maxMouseCoordinate), y: try inputF32(&r, limit: maxMouseCoordinate))
        case 0x11: return .mouseButton(button: try r.u8(), down: try r.u8() != 0)
        case 0x12: return .mouseWheel(dx: try inputF32(&r, limit: maxWheelNotches), dy: try inputF32(&r, limit: maxWheelNotches))
        case 0x13: return .key(usage: try r.u16(), down: try r.u8() != 0)
        case 0x14: return .releaseAll
        case 0x15:
            let w = try r.u16(), h = try r.u16()
            guard r.remaining > 0 else { return .viewSize(w: w, h: h) }
            return .viewSizeOnScreen(w: w, h: h, screen: ViewerScreen(w: try r.u16(), h: try r.u16(), scale: try r.u16()))
        case 0x20: return .requestKeyframe
        case 0x21: return .setMode(mode: StreamMode(rawValue: try r.u8()) ?? .fast, bitrateKbps: try r.u32(), maxFps: try r.u8())
        case 0x30: return .ping(clientTimeUs: try r.u64())
        case 0x50: return .clipboard(try ClipboardData.read(&r))
        case 0x52: return .clipboardSwitch(on: try r.u8())
        case 0x53: return .clipboardTakes(formats: try r.u32())
        case 0x49: return .updateHost
        case 0x62: return .audioEnable(try r.u8() != 0)
        case 0x0A:
            let vote = try r.u8()
            guard vote <= 1, r.remaining == 0 else { throw WireError.malformed("invalid PairConfirm") }
            return .pairConfirm(vote == 1)
        case 0x70...0x7F: return .file(try FileMessage.read(type: t, &r))
        case 0x90...0x95: return .securityKey(try SecurityKeyMessage.decode(d))
        case 0xA0...0xA4: return .usb(try USBMessage.decode(d))
        case 0xB0...0xB3: return .udp(try UdpPathMessage.decode(d, anyCloseReason: true))
        case 0xD1: return .powerCommand(action: try r.u8())
        case 0xD3: return .privacySwitch(on: try r.u8())
        case 0x1B: return .touch(try TouchContact.read(&r))
        case 0x1C: return .pen(try PenState.read(&r))
        case 0xD8...0xDD: return .pad(try PadMessage.decode(d))
        case 0xF0...0xF5: return .folder(try FolderMessage.read(type: t, &r))
        case 0xF6: return .filesHello(version: try r.u16(), flags: try r.u32(), name: try r.str())
        case StreamMessage.types: return .stream(try StreamMessage.decode(d, from: .viewer))
        case SoundMessage.fromViewer: return .sound(try SoundMessage.read(type: t, &r))
        case 0x80: return .latencyEnable(flags: try r.u8())
        case 0x82:
            let n = try r.u16(), f = try r.u8()
            return .latencyReport(LatencyReport(samples: n, flags: f, hostUs: try r.u32(), networkUs: try r.u32(), queueUs: try r.u32(), decodeUs: try r.u32(),
                                                renderUs: try r.u32(), scanoutUs: try r.u32(), totalUs: try r.u32(), groundTruthUs: try r.u32()))
        case 0x16:
            let mode = try r.u8()
            return mode == 5 ? .matchDisplay(try DisplayMatch.read(&r)) : .setDisplayPreference(mode: mode)
        case 0x1A: return .selectDisplay(id: try r.u32())
        case AwayServer.messageType: return .awayServer(try AwayServer.read(&r))
        case 0x17: return .scroll(precise: try r.u8() & 1 != 0, dx: try inputF32(&r, limit: maxWheelNotches), dy: try inputF32(&r, limit: maxWheelNotches))
        case 0x18: return .mouseDelta(dx: Int16(bitPattern: try r.u16()), dy: Int16(bitPattern: try r.u16()))
        case 0x19:
            switch try r.u8() {
            case 0: return .keyExtra(.lockState(try r.u8()))
            case 1: return .keyExtra(.consumerKey(usage: try r.u16(), down: try r.u8() != 0))
            case 2:
                let bytes = try r.bytes(Int(try r.u16())), s = String(decoding: bytes, as: UTF8.self)
                // Invalid UTF-8 comes out as other bytes. The error doesn't say what was typed.
                guard bytes.elementsEqual(s.utf8), let t = InputText(s) else { throw WireError.malformed("typed text") }
                return .keyExtra(.text(t))
            case let k: return .keyExtra(.unknown(kind: k))
            }
        default: throw WireError.unknownMessage(t)
        }
    }
}

/// `HostState.screen` (PROTOCOL.md §3.7): what the host's screen shows.
public enum HostScreen: UInt8, CaseIterable, Sendable {
    case desktop = 0
    /// An administrator approval (UAC) prompt.
    case adminPrompt = 1
    /// The lock or sign-in screen.
    case lock = 2
    /// Another protected screen; also any value this version doesn't know.
    case protected = 3
    /// Another session than the streamed user's is at the screen (*Switch user*).
    case otherSession = 4
}

/// `HostState.access` (§3.7).
public struct HostScreenAccess: OptionSet, Sendable, Equatable {
    public let rawValue: UInt8
    public init(rawValue: UInt8) { self.rawValue = rawValue }
    /// The stream shows the screen.
    public static let shown = HostScreenAccess(rawValue: 1)
    /// The viewer's input reaches it.
    public static let input = HostScreenAccess(rawValue: 2)
    /// Only with the desktop: the host said before what its screen shows, and can't tell any more.
    public static let unsure = HostScreenAccess(rawValue: 4)
}

public struct HostScreenState: Sendable, Equatable {
    public var screen: HostScreen
    public var access: HostScreenAccess
    public init(screen: HostScreen, access: HostScreenAccess) { self.screen = screen; self.access = access }
    /// What a viewer goes by until the host says something.
    public static let desktop = HostScreenState(screen: .desktop, access: [.shown, .input])
    /// The host can't tell any more. A viewer goes on as at the desktop.
    public static let unsure = HostScreenState(screen: .desktop, access: [.shown, .input, .unsure])

    /// The state as a viewer applies it (§3.7): a normal desktop never locks input out, input
    /// never goes to a screen that isn't shown, and another session is never seen or controlled.
    public var effective: HostScreenState {
        switch screen {
        case .desktop: return .desktop
        case .otherSession: return HostScreenState(screen: screen, access: [])
        case .adminPrompt, .lock, .protected:
            guard access.contains(.shown) else { return HostScreenState(screen: screen, access: []) }
            return HostScreenState(screen: screen, access: access.intersection([.shown, .input]))
        }
    }
}

/// What one viewer was told of this computer's screen (§3.7).
public struct HostScreenTold: Sendable {
    private var last: HostScreenState?

    public init() {}

    /// `shows`: what the screen shows now; nil: nobody can tell. Returns what to tell the viewer, if anything.
    public mutating func next(_ shows: HostScreenState?) -> HostScreenState? {
        // A host that never could tell stays silent.
        guard let now = shows ?? (last == nil ? nil : .unsure), now != last else { return nil }
        last = now
        return now
    }
}

/// What kind of computer the host is (PROTOCOL.md §3.8): for wording and for choosing what to offer.
/// What it can do is told by its capability messages.
public enum HostType: UInt8, CaseIterable, Sendable {
    /// Not said, or a type this version doesn't know: a computer, with nothing specific to a system.
    case unknown = 0
    case mac = 1
    case windows = 2
    case linux = 3

    /// As in "the PC", in the viewer's texts.
    public var noun: String {
        switch self {
        case .mac: return "Mac"
        case .windows: return "PC"
        case .linux, .unknown: return "computer"
        }
    }

    /// The same where this Mac could be meant too: "the PC", "the other computer".
    public var theOther: String { self == .mac || self == .windows ? "the \(noun)" : "the other computer" }

    /// The name it is saved under in viewer.json, as Glide Cloud and Tailscale also call it.
    public var name: String {
        switch self {
        case .mac: return "mac"
        case .windows: return "windows"
        case .linux: return "linux"
        case .unknown: return "unknown"
        }
    }

    public init(name: String?) {
        switch name?.lowercased() {
        case "mac", "macos": self = .mac
        case "windows": self = .windows
        case "linux": self = .linux
        default: self = .unknown
        }
    }
}

/// The meeting point where the sender can be reached from anywhere (PROTOCOL.md §3.9,
/// docs/AWAY_PROTOCOL.md). Both directions.
public enum AwayServer: Equatable, Sendable, CustomDebugStringConvertible {
    case none
    /// Its link, not checked yet. It holds an access key: never log it.
    case at(String)
    /// Its user turned this off.
    case off

    public static let messageType: UInt8 = 0x48
    static let maxLink = 512

    public var debugDescription: String {
        switch self {
        case .none: return "none"
        case .at: return "at(…)"
        case .off: return "off"
        }
    }

    public var encoded: Data {
        var w = ByteWriter()
        w.u8(Self.messageType)
        switch self {
        case .none: w.u8(0)
        case let .at(link): w.u8(1); w.str(link)
        case .off: w.u8(2)
        }
        return w.data
    }

    /// A state this version doesn't know, or a link that is none, counts as an unknown message: ignored.
    static func read(_ r: inout ByteReader) throws -> AwayServer {
        switch try? r.u8() {
        case 0: return .none
        case 1:
            // `str` would replace bytes that aren't UTF-8.
            if let n = try? r.u16(), n <= maxLink, let b = try? r.bytes(Int(n)), let link = String(data: b, encoding: .utf8) { return .at(link) }
        case 2: return .off
        default: break
        }
        throw WireError.unknownMessage(messageType)
    }
}

/// Host -> Client messages.
public enum HostMessage {
    /// Auth phase result (§2.4); nonzero closes the connection.
    case authResult(AuthCode)
    /// Pairing: the host's nonce n_h, opening the msg2 commitment (§2.4).
    case pairReveal(nonce: Data)
    case serverHello(version: UInt16, hostName: String, config: VideoConfig)
    case videoConfig(VideoConfig)
    case sharpLayerConfig(VideoConfig)
    case pong(clientTimeUs: UInt64, hostTimeUs: UInt64)
    case videoFrame(frameId: UInt32, captureTimeUs: UInt64, keyframe: Bool, refresh: Bool = false, sharp: Bool = false, rects: [FrameRect]? = nil, data: Data)
    case cursorPos(x: Float, y: Float, visible: Bool)
    case cursorShape(id: UInt32, w: UInt16, h: UInt16, hotX: UInt16, hotY: UInt16, bgra: Data)
    case cursorShapeRef(id: UInt32)
    case clipboard(ClipboardData)
    /// `formats`: ClipboardData.capsText | capsPNG; `maxBytes`: largest payload the host accepts.
    case clipboardCaps(formats: UInt32, maxBytes: UInt32)
    case audioConfig(AudioConfig)
    /// `data`: interleaved s16le samples (codec 1) or an Opus packet (codec 2).
    case audioFrame(seq: UInt32, captureTimeUs: UInt64, data: Data)
    case file(FileMessage)
    /// §3.4, only after the viewer's LatencyEnable.
    case frameTiming(FrameTiming)
    /// Outcome of a session-only window resize or release (§3.3).
    case displayMatchResult(token: UInt32, result: DisplayMatch.Result)
    /// Current display preference (`DisplayModePreference.wireValue`) and mode: "looks like" size in
    /// points, `hidpi` = Retina backing (§3.3). Sent after ServerHello and whenever it changes.
    case displayInfo(preference: UInt8, modeW: UInt16, modeH: UInt16, hidpi: Bool)
    /// §3.5 (caps bit 13 only): the Mac's displays in list order; `selected` 0 = following the default.
    case displayList(streamed: UInt32, selected: UInt32, displays: [DisplayDescriptor])
    /// §3.5 (caps bit 13 only): `reason` is a `DisplayChangeReason` raw value.
    case displayChanged(id: UInt32, reason: UInt8, requested: UInt32)
    /// §3.6, only to viewers with caps bit 12, after ServerHello.
    case inputCaps(InputCaps)
    /// §3.6: not all of the viewer's typed text was seen where it went.
    case textMissing
    /// §3.7, only to viewers with caps bit 21: what the host's screen shows.
    case hostState(HostScreenState)
    /// §3.8, to every viewer: the first message after ServerHello.
    case hostType(HostType)
    /// §3.9, to every viewer, right after `hostType`.
    case awayServer(AwayServer)
    /// Game controllers (§11).
    case pad(PadMessage)
    /// §3.11, to every viewer in a direct session: the host's version, and who updates it.
    case hostApp(by: UpdatedBy, version: String)
    /// §3.11, to a viewer that sent `updateHost`: how the update goes.
    case updateState(UpdateStep, percent: UInt8, version: String)
    /// §7 (0x90–0x95), only to viewers with caps bit 17.
    case securityKey(SecurityKeyMessage)
    /// §8 (0xA0–0xA4), only to viewers with caps bit 18.
    case usb(USBMessage)
    /// §9 (UdpOffer, VideoPath), only to viewers with caps bit 19.
    case udp(UdpPathMessage)
    /// §15 (0xF1, 0xF3): answers to the viewer that looks through this host's files.
    case folder(FolderMessage)
    /// §13 (0xE8–0xEF), only to viewers with caps bits 13 and 29.
    case stream(StreamMessage)
    /// §12 (these three), only to viewers with caps bit 25.
    case powerCaps(PowerCaps)
    /// `status`: a `PowerStatus`.
    case powerResult(action: UInt8, status: UInt8)
    /// `reason`: a `PrivacyReason`.
    case privacyState(on: Bool, reason: UInt8)
    /// §3.2 (SoundCaps, only to viewers with caps bit 10 or 27) and §14 (MicState).
    case sound(SoundMessage)

    public var encoded: Data {
        switch self {
        case let .powerCaps(c): return c.encoded
        case let .powerResult(a, s): return Data([0xD2, a, s])
        case let .privacyState(on, reason): return Data([0xD4, on ? 1 : 0, reason])
        case let .videoFrame(id, t, key, refresh, sharp, rects, data):
            let cap = 14 + (rects.map { 2 + $0.count * 8 } ?? 0) + data.count
            var w = ByteWriter(capacity: cap)
            let flags: UInt8 = (key ? 1 : 0) | (refresh ? 2 : 0) | (sharp ? 4 : 0) | (rects != nil ? 8 : 0)
            w.u8(0x40); w.u32(id); w.u64(t); w.u8(flags)
            if let rects {
                w.u16(UInt16(rects.count))
                for r in rects { w.u16(r.x); w.u16(r.y); w.u16(r.w); w.u16(r.h) }
            }
            w.bytes(data)
            return w.data
        case let .audioFrame(seq, t, data):
            var w = ByteWriter(capacity: 13 + data.count)
            w.u8(0x61); w.u32(seq); w.u64(t); w.bytes(data)
            return w.data
        case let .file(m):
            return m.encoded
        case let .securityKey(m):
            return m.encoded
        case let .usb(m):
            return m.encoded
        case let .udp(m):
            return m.encoded
        case let .folder(m):
            return m.encoded
        case let .stream(m):
            return m.encoded
        case let .sound(m):
            return m.encoded
        case let .cursorPos(x, y, vis):
            var w = ByteWriter(capacity: 10); w.u8(0x41); w.f32(x); w.f32(y); w.u8(vis ? 1 : 0); return w.data
        case let .cursorShape(id, cw, ch, hx, hy, bgra):
            var w = ByteWriter(capacity: 13 + bgra.count)
            w.u8(0x42); w.u32(id); w.u16(cw); w.u16(ch); w.u16(hx); w.u16(hy); w.bytes(bgra)
            return w.data
        case let .cursorShapeRef(id):
            var w = ByteWriter(capacity: 5); w.u8(0x43); w.u32(id); return w.data
        case let .pong(c, h):
            var w = ByteWriter(capacity: 17); w.u8(0x31); w.u64(c); w.u64(h); return w.data
        case let .frameTiming(ft):
            var w = ByteWriter(capacity: 34); w.u8(0x81); ft.write(&w); return w.data
        case let .clipboard(c):
            var w = ByteWriter(capacity: 1 + c.encodedSize); w.u8(0x50); c.write(&w); return w.data
        case let .authResult(c):
            var w = ByteWriter(capacity: 2); w.u8(0x08); w.u8(c.rawValue); return w.data
        case let .pairReveal(n):
            var w = ByteWriter(capacity: 1 + n.count); w.u8(0x09); w.bytes(n); return w.data
        case let .serverHello(v, name, cfg):
            var w = ByteWriter(capacity: 16 + min(name.utf8.count, Int(UInt16.max)))
            w.u8(0x02); w.u16(v); w.str(name); cfg.write(&w)
            return w.data
        case let .videoConfig(cfg):
            var w = ByteWriter(capacity: 12); w.u8(0x03); cfg.write(&w); return w.data
        case let .sharpLayerConfig(cfg):
            var w = ByteWriter(capacity: 12); w.u8(0x04); cfg.write(&w); return w.data
        case let .clipboardCaps(f, m):
            var w = ByteWriter(capacity: 9); w.u8(0x51); w.u32(f); w.u32(m); return w.data
        case let .audioConfig(c):
            var w = ByteWriter(capacity: 9); w.u8(0x60); c.write(&w); return w.data
        case let .displayMatchResult(token, result):
            var w = ByteWriter(capacity: 6); w.u8(0x4B); w.u32(token); w.u8(result.rawValue); return w.data
        case let .displayInfo(p, mw, mh, hi):
            var w = ByteWriter(capacity: 7); w.u8(0x05); w.u8(p); w.u16(mw); w.u16(mh); w.u8(hi ? 1 : 0); return w.data
        case let .displayList(streamed, selected, ds):
            let list = ds.prefix(255)
            var w = ByteWriter(capacity: 10 + list.count * 32)
            w.u8(0x06); w.u32(streamed); w.u32(selected)
            w.u8(UInt8(list.count))
            for d in list { d.write(&w) }
            return w.data
        case let .displayChanged(id, reason, requested):
            var w = ByteWriter(capacity: 10); w.u8(0x07); w.u32(id); w.u8(reason); w.u32(requested); return w.data
        case let .inputCaps(c):
            var w = ByteWriter(capacity: 5); w.u8(0x44); w.u32(c.rawValue); return w.data
        case .textMissing: return Data([0x45])
        case let .hostState(s):
            var w = ByteWriter(capacity: 3); w.u8(0x46); w.u8(s.screen.rawValue); w.u8(s.access.rawValue); return w.data
        case let .hostType(t):
            var w = ByteWriter(capacity: 2); w.u8(0x47); w.u8(t.rawValue); return w.data
        case let .awayServer(m):
            return m.encoded
        case let .pad(m): return m.encoded
        case let .hostApp(by, version):
            var w = ByteWriter(capacity: 4 + version.utf8.count); w.u8(0x49); w.u8(by.rawValue); w.str(version); return w.data
        case let .updateState(step, percent, version):
            var w = ByteWriter(capacity: 5 + version.utf8.count); w.u8(0x4A); w.u8(step.wire); w.u8(percent); w.str(version); return w.data
        }
    }

    /// Only the channel can identify an AuthResult in place of the host proof.
    /// A later AuthResult, even on a connection with proofs, uses the old range.
    package static func decode(_ d: Data, proofRefusal: AuthCode?) throws -> HostMessage {
        if let code = proofRefusal, d == Data([0x08, code.rawValue]) { return .authResult(code) }
        return try decode(d)
    }

    public static func decode(_ d: Data) throws -> HostMessage {
        var r = ByteReader(d)
        let t = try r.u8()
        switch t {
        case 0x08:
            guard let code = AuthCode(rawValue: try r.u8()), r.remaining == 0, code != .identityRefused else { throw WireError.malformed("invalid AuthResult") }
            return .authResult(code)
        case 0x09:
            guard r.remaining == 32 else { throw WireError.malformed("invalid PairReveal") }
            return .pairReveal(nonce: try r.bytes(32))
        case 0x02:
            let v = try r.u16(), name = try r.str()
            return .serverHello(version: v, hostName: name, config: try VideoConfig.read(&r))
        case 0x03: return .videoConfig(try VideoConfig.read(&r))
        case 0x04: return .sharpLayerConfig(try VideoConfig.read(&r))
        case 0x31: return .pong(clientTimeUs: try r.u64(), hostTimeUs: try r.u64())
        case 0x40:
            let id = try r.u32(), ts = try r.u64(), flags = try r.u8()
            var rects: [FrameRect]?
            if flags & 8 != 0 {
                let n = Int(try r.u16())
                guard n <= r.remaining / 8 else { throw WireError.truncated }
                var arr: [FrameRect] = []
                arr.reserveCapacity(n)
                for _ in 0..<n { arr.append(FrameRect(x: try r.u16(), y: try r.u16(), w: try r.u16(), h: try r.u16())) }
                rects = arr
            }
            return .videoFrame(frameId: id, captureTimeUs: ts, keyframe: flags & 1 != 0, refresh: flags & 2 != 0, sharp: flags & 4 != 0, rects: rects, data: r.restSlice())
        case 0x41: return .cursorPos(x: try r.f32(), y: try r.f32(), visible: try r.u8() != 0)
        case 0x42:
            let id = try r.u32(), cw = try r.u16(), ch = try r.u16(), hx = try r.u16(), hy = try r.u16()
            return .cursorShape(id: id, w: cw, h: ch, hotX: hx, hotY: hy, bgra: try r.bytes(Int(cw) * Int(ch) * 4))
        case 0x43: return .cursorShapeRef(id: try r.u32())
        case 0x50: return .clipboard(try ClipboardData.read(&r))
        case 0x51: return .clipboardCaps(formats: try r.u32(), maxBytes: try r.u32())
        case 0x60: return .audioConfig(try AudioConfig.read(&r))
        case 0x61: return .audioFrame(seq: try r.u32(), captureTimeUs: try r.u64(), data: r.restSlice())
        case 0x70...0x7F: return .file(try FileMessage.read(type: t, &r))
        case 0x90...0x95: return .securityKey(try SecurityKeyMessage.decode(d))
        case 0xA0...0xA4: return .usb(try USBMessage.decode(d))
        case 0xB0...0xB3: return .udp(try UdpPathMessage.decode(d))
        case 0xD0: return .powerCaps(try PowerCaps.read(&r))
        case 0xD2: return .powerResult(action: try r.u8(), status: try r.u8())
        case 0xD4: return .privacyState(on: try r.u8() != 0, reason: try r.u8())
        case 0xD8...0xDD: return .pad(try PadMessage.decode(d))
        case 0xF0...0xF5: return .folder(try FolderMessage.read(type: t, &r))
        case StreamMessage.types: return .stream(try StreamMessage.decode(d, from: .host))
        case 0xE0, 0xE4: return .sound(try SoundMessage.read(type: t, &r))
        case 0x81: return .frameTiming(try FrameTiming.read(&r))
        case 0x4B:
            let token = try r.u32()
            guard let result = DisplayMatch.Result(rawValue: try r.u8()), r.remaining == 0 else { throw WireError.malformed("DisplayMatchResult") }
            return .displayMatchResult(token: token, result: result)
        case 0x05: return .displayInfo(preference: try r.u8(), modeW: try r.u16(), modeH: try r.u16(), hidpi: try r.u8() != 0)
        case 0x06:
            let streamed = try r.u32(), selected = try r.u32(), n = Int(try r.u8())
            return .displayList(streamed: streamed, selected: selected, displays: try (0..<n).map { _ in try DisplayDescriptor.read(&r) })
        case 0x07: return .displayChanged(id: try r.u32(), reason: try r.u8(), requested: try r.u32())
        case 0x44: return .inputCaps(InputCaps(rawValue: try r.u32()))
        case 0x45: return .textMissing
        case 0x46: return .hostState(HostScreenState(screen: HostScreen(rawValue: try r.u8()) ?? .protected, access: HostScreenAccess(rawValue: try r.u8())))
        case 0x47: return .hostType(HostType(rawValue: try r.u8()) ?? .unknown)
        case AwayServer.messageType: return .awayServer(try AwayServer.read(&r))
        case 0x49: return .hostApp(by: UpdatedBy(wire: try r.u8()), version: try r.str())
        case 0x4A: return .updateState(UpdateStep(wire: try r.u8()), percent: min(try r.u8(), 100), version: try r.str())
        default: throw WireError.unknownMessage(t)
        }
    }
}
