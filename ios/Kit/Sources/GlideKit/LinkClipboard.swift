import Foundation
import GlideCore

/// What is pasted on the other computer: text, or a picture as a PNG file. Text wins, as on the other computers.
public struct ClipboardPayload: Equatable, Sendable {
    public var text: String?
    public var png: Data?
    public init(text: String? = nil, png: Data? = nil) { (self.text, self.png) = (text, png) }

    /// Nothing was pasted. `why` is for the person; nil: there was nothing.
    struct No: Error { var why: String? }

    func message(seq: UInt32, _ offer: ViewerClipboard.Offer) -> Result<ClipboardData, No> {
        if let text, !text.isEmpty {
            let wire = ClipboardText.toWire(text)
            guard offer.formats & ClipboardData.capsText != 0, !wire.isEmpty else { return .failure(No()) }
            guard wire.utf8.count <= offer.maxBytes else { return .failure(No(why: "That is too much text to paste.")) }
            return .success(ClipboardData(seq: seq, text: wire))
        }
        guard let png, !png.isEmpty else { return .failure(No()) }
        guard offer.formats & ClipboardData.capsPNG != 0 else { return .failure(No(why: "The other computer takes no pictures from the clipboard.")) }
        guard png.count <= offer.maxBytes else { return .failure(No(why: Self.tooLarge)) }
        guard ClipboardPNG.refusal(png) == nil else { return .failure(No(why: "That picture can't be pasted.")) }
        return .success(ClipboardData(seq: seq, png: png))
    }

    public static let tooLarge = "That picture is too large to paste."
}

/// What was copied on the other computer. Nothing in it: nothing came, or `problem` says why it wasn't taken.
public struct ClipboardCopyResult: Equatable, Sendable {
    public var text: String?
    /// A PNG file whose size was checked, so that it can be unpacked (PROTOCOL.md §5).
    public var png: Data?
    /// A password, for example: not to other devices, and not for long.
    public var isPrivate = false
    public var problem: String?
    public var isEmpty: Bool { text == nil && png == nil }

    public init() {}

    init(_ c: ClipboardData) {
        guard c.payloadBytes <= ClipboardData.maxBytes else { problem = "That is too much to copy."; return }
        isPrivate = c.privacy == .concealed
        if let t = c.text, !t.isEmpty { text = t }
        guard let p = c.png else { return }
        if ClipboardPNG.refusal(p) == nil { png = p } else if text == nil { problem = "That picture can't be copied." }
    }
}
