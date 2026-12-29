import AppKit
import GlideCore

/// Files copied on the other computer, on this Mac's pasteboard (PROTOCOL.md §6.7, §6.8). Only how many there are is
/// known when they are put there. Their paths are made when something pastes, and `PasteFolder` gets the contents
/// when that reads them.
final class PastePromise {
    /// One of the files or folders. The pasteboard asks for one at a time.
    private final class Item: NSObject, NSPasteboardItemDataProvider {
        let index: Int
        weak var all: PastePromise?
        init(_ index: Int, _ all: PastePromise) { self.index = index; self.all = all }
        func pasteboard(_ pasteboard: NSPasteboard?, item: NSPasteboardItem, provideDataForType type: NSPasteboard.PasteboardType) {
            guard type == .fileURL, let all, let urls = all.urls(), index < urls.count else { return }
            all.put(urls[index], item, index)
        }
    }

    private var items: [Item] = []
    private let find: () -> [URL]?
    private let lost: () -> Void
    private var found: [URL]?, failed: Date?
    /// The first address was given, so soon it is known whether the pasteboard has it.
    private var checked = false, checking = false
    private weak var pasteboard: NSPasteboard?
    private var at = 0

    /// What the pasteboard does. Tests have their own.
    var set: (NSPasteboardItem, String) -> Bool = { $0.setString($1, forType: .fileURL) }
    var has: (NSPasteboard, Int) -> Bool = { pb, i in
        guard let all = pb.pasteboardItems, i < all.count else { return false }
        return all[i].string(forType: .fileURL)?.isEmpty == false
    }

    /// `find`: where they are. Blocks; nil: they can't be pasted now. `lost`: called once, later on the main thread, if
    /// the pasteboard doesn't take an address. It refuses one of a file that this program may not read, and the
    /// program that pastes only hears that there is nothing.
    init(count: Int, lost: @escaping () -> Void = {}, find: @escaping () -> [URL]?) {
        self.find = find
        self.lost = lost
        items = (0..<count).map { Item($0, self) }
    }

    /// Main thread. The new `changeCount`. Keep this object as long as they are on the pasteboard.
    func write(to pb: NSPasteboard) -> Int {
        // Not for the person's other devices: Universal Clipboard would read it by itself.
        pb.prepareForNewContents(with: .currentHostOnly)
        pb.writeObjects(items.map { one in
            let item = NSPasteboardItem()
            item.setDataProvider(one, forTypes: [.fileURL])
            // Clipboard managers read everything else that is copied, and that would fetch the names.
            for t in [ClipboardPasteboard.promisedType, ClipboardPasteboard.transientType] { item.setData(Data(), forType: t) }
            return item
        })
        (pasteboard, at) = (pb, pb.changeCount)
        return at
    }

    private func put(_ url: URL, _ item: NSPasteboardItem, _ index: Int) {
        let taken = set(item, url.absoluteString)
        guard !checked else { return }
        checked = true
        // Not in here: the pasteboard is still waiting for the answer.
        DispatchQueue.main.asyncAfter(deadline: .now() + (taken ? 0.3 : 0)) { [weak self] in
            guard let self, let pb = pasteboard, pb.changeCount == at else { return }
            checking = true
            defer { checking = false }
            if !taken || !has(pb, index) { lost() }
        }
    }

    private func urls() -> [URL]? {
        if checking { return nil }  // it doesn't have it, and asks again
        if let found { return found }
        // The next items of the same paste don't wait again.
        if let failed, Date().timeIntervalSince(failed) < 2 { return nil }
        found = find()
        failed = found == nil ? Date() : nil
        return found
    }
}

/// Joins the files copied on the other computer (`FilePaste`) with this Mac's pasteboard and the folder they are in while
/// they are pasted. One for each session window, and one for each session with a viewer.
final class PasteHere: @unchecked Sendable {
    /// Whoever pastes waits for the names, and Glide's main thread with them.
    static let patience: TimeInterval = 5
    static let slow = "The other computer is still listing the copied files. Paste again in a moment"
    static let others = "Can't paste: the other computer sent other files than were copied"

    /// Why nothing can be pasted, and what works instead.
    enum Trouble: Hashable {
        /// macOS asks the person now.
        case asking
        case notAllowed
        /// macOS doesn't mount the folder, or the pasteboard doesn't take what is in it.
        case refused

        func text(_ end: FilePaste.End) -> String {
            let there = "on the other computer, choose Files → Send files copied here"
            switch (self, end) {
            case (.asking, .viewer): return "macOS asks whether Glide may access files on a network volume. Allow it to paste what you copied there, or get the files with ⌃⌥⇧V"
            case (.asking, _): return "macOS asks whether Glide may access files on a network volume. Allow it to paste files copied on the other computer. Or, \(there)."
            case (.notAllowed, .viewer): return "macOS doesn't let Glide paste files copied there. Get them with ⌃⌥⇧V, or allow Glide in \(PasteHere.settings)"
            case (.notAllowed, _): return "macOS doesn't let Glide paste files copied on the other computer. Allow it in \(PasteHere.settings). Or, \(there)."
            case (.refused, .viewer): return "Files copied there can't be pasted here directly. Get them with ⌃⌥⇧V instead"
            case (.refused, _): return "Files copied on the other computer can't be pasted here directly. Instead, \(there)."
            }
        }

        var logText: String {
            switch self {
            case .asking: return "macOS asks whether Glide may read the folder for copied files. Until then they can't be pasted here"
            case .notAllowed: return "macOS doesn't let Glide read the folder for copied files (network volumes), so they can't be pasted here"
            case .refused: return "macOS didn't take the folder for copied files, so they can't be pasted here"
            }
        }
    }
    static let settings = "System Settings → Privacy & Security → Files & Folders"

    let paste: FilePaste
    private let mount: PasteMount
    /// Tells somebody at a Mac that is controlled, who sees no session window.
    private let notify: (String) -> Void
    private let event: Forward
    /// Main thread: what puts things on this Mac's clipboard while a connection syncs it.
    weak var sync: ClipboardSync? { didSet { if sync != nil { changed() } } }
    // Main thread: what was put on the pasteboard last, and that it will be once more.
    private var shown: FilePaste.Clip?
    /// Main thread: what was copied last on the other computer, and this Mac's clipboard at that time.
    private var since: (clip: FilePaste.Clip, mark: ClipboardSync.Since)?
    private var again: DispatchWorkItem?
    /// What was said since the last time that files could be pasted.
    private var said: Set<Trouble> = []
    /// Glide may read the files, but the pasteboard didn't take them.
    private var useless = false

    /// `tell`: called on any thread, with everything but `.changed`.
    init(_ end: FilePaste.End, limits: FileLimits, mount: (FilePaste) -> PasteMount = { PasteMount($0) },
         notify: @escaping (String) -> Void = { HostNotifier.shared.cantPaste($0) }, tell: @escaping (FilePaste.Event) -> Void) {
        self.notify = notify
        let event = Forward(tell)
        self.event = event
        paste = FilePaste(end, limits: limits) { event.say($0) }
        self.mount = mount(paste)
        self.mount.gone = { [weak self] in
            DispatchQueue.main.async {
                log("files: macOS gave up the folder for copied files. They are offered again")
                self?.changed()
            }
        }
        event.changed = { [weak self] in DispatchQueue.main.async { self?.changed() } }
    }

    private final class Forward: @unchecked Sendable {
        private let lock = NSLock()
        private var tell: (FilePaste.Event) -> Void
        /// Set once, before anything happens.
        var changed: () -> Void = {}
        init(_ tell: @escaping (FilePaste.Event) -> Void) { self.tell = tell }
        func say(_ e: FilePaste.Event) { if e == .changed { changed() } else { lock.withLock { tell }(e) } }
        func set(_ t: @escaping (FilePaste.Event) -> Void) { lock.withLock { tell = t } }
    }

    private func tell(_ e: FilePaste.Event) { event.say(e) }

    /// Another session has it from now on. What happened before is still told to the one that had it.
    func tell(_ to: @escaping (FilePaste.Event) -> Void) { paste.flush { [event] in event.set(to) } }

    /// The session window or the session is over.
    func end() {
        paste.disconnected()
        mount.end()
    }

    /// One copy, while Glide finds out whether it can be pasted. Main thread.
    private final class Asked: @unchecked Sendable {
        let clip: FilePaste.Clip, lost: Bool
        /// `before`: not answered yet. If that is the same copy, what is known about it still holds.
        init(_ clip: FilePaste.Clip, lost: Bool, before: Asked?) {
            (self.clip, self.lost) = (clip, lost || before?.clip == clip && before?.lost == true)
        }
    }
    /// Reads finish one at a time, but their answers can reach the main queue out of order.
    private var pending: Asked?

    /// Main thread: something else is on the other computer's clipboard. `lost`: no, but the pasteboard didn't take it.
    private func changed(lost: Bool = false) {
        again?.cancel()
        guard let clip = paste.current else {
            pending = nil
            shown = nil
            since = nil
            sync?.promise { nil }  // only the files go: anything else on this Mac's clipboard is not theirs
            return mount.release()  // programs that wait for the connection still have it for a while
        }
        guard let sync else { return }
        if since?.clip != clip { since = (clip, sync.since()) }
        guard !useless else { return withdraw(clip) }
        let asked = Asked(clip, lost: lost, before: pending)
        pending = asked
        mount.prepare(asking: { [weak self] in
            DispatchQueue.main.async {
                guard let self, self.pending === asked, self.paste.current == clip else { return }
                self.withdraw(clip)
                self.say(.asking)
            }
        }, { [weak self, weak sync] answer in
            DispatchQueue.main.async {
                guard let self, self.pending === asked else { return }
                self.pending = nil
                guard self.paste.current == clip else { return }
                switch answer {
                case .over: return
                case .notAllowed: self.cant(.notAllowed, clip)
                case .refused: self.cant(.refused, clip)
                case .ready where asked.lost:
                    self.useless = true
                    self.cant(.refused, clip)
                case .ready:
                    self.said = []
                    // The same once more, only if the person hasn't copied anything else here.
                    sync?.promise(again: self.shown == clip, since: self.since?.mark) { self.promise(clip) }
                    self.shown = clip
                }
            }
        })
    }

    private func cant(_ why: Trouble, _ clip: FilePaste.Clip) {
        withdraw(clip)
        mount.release()
        say(why)
    }

    /// Main thread: `clip` can't be pasted, or not yet. At both ends alike, ⌘V then pastes nothing rather than what was
    /// on this Mac's clipboard before.
    private func withdraw(_ clip: FilePaste.Clip) {
        shown = nil
        guard let since, since.clip == clip else { return }
        sync?.withdraw(since.mark) { [weak self] in self?.paste.current == clip }
    }

    private func say(_ why: Trouble) {
        guard said.insert(why).inserted else { return }
        log("files: \(why.logText)")
        let text = why.text(paste.end)
        tell(why == .asking ? .info(text) : .failed(text))
        if paste.end == .host { notify(text) }
    }

    /// Main thread: a program pasted, and got nothing.
    private func lost(_ clip: FilePaste.Clip) {
        guard paste.current == clip, shown == clip else { return }
        log("files: the pasteboard didn't take the address of a copied file")
        withdraw(clip)
        mount.doubt()
        changed(lost: true)
    }

    /// By now something newer may have been copied.
    private func promise(_ clip: FilePaste.Clip) -> PastePromise? {
        guard paste.current == clip else { return nil }
        return PastePromise(count: clip.items, lost: { [weak self] in self?.lost(clip) }) { [weak self] in self?.files(clip) }
    }

    /// Main thread: a program pastes.
    private func files(_ clip: FilePaste.Clip) -> [URL]? {
        switch mount.files(clip, wait: Self.patience) {
        case let .success(urls):
            // The pasteboard refuses them if Glide may not read them any more, and doesn't always say so.
            mount.recheck { [weak self] in DispatchQueue.main.async { self?.lost(clip) } }
            return urls
        case let .failure(why):
            if why != .told { tell(.failed(why == .slow ? Self.slow : Self.others)) }
            // The pasteboard asks only once for each thing on it. Not at once and not for ever, because a program that
            // looks at every change would come back each time.
            let w = DispatchWorkItem { [weak self] in self?.changed() }
            again = w
            DispatchQueue.main.asyncAfter(deadline: .now() + 3, execute: w)
            return nil
        }
    }
}
