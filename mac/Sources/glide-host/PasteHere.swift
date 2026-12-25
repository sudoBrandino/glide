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
            guard type == .fileURL, let urls = all?.urls(), index < urls.count else { return }
            item.setString(urls[index].absoluteString, forType: .fileURL)
        }
    }

    private var items: [Item] = []
    private let find: () -> [URL]?
    private var found: [URL]?, failed: Date?

    /// `find`: where they are. Blocks; nil: they can't be pasted now.
    init(count: Int, find: @escaping () -> [URL]?) {
        self.find = find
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
        return pb.changeCount
    }

    private func urls() -> [URL]? {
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
    /// Only on a Mac that controls another one: there it's the person's to do something about it.
    static let refused = "Files copied there can't be pasted here directly. Get them with ⌃⌥⇧V instead"
    static let others = "Can't paste: the other computer sent other files than were copied"

    let paste: FilePaste
    private let mount: PasteMount
    private let event: Forward
    /// Main thread: what puts things on this Mac's clipboard while a connection syncs it.
    weak var sync: ClipboardSync? { didSet { if sync != nil { changed() } } }
    // Main thread: what was put on the pasteboard last, and that it will be once more.
    private var shown: FilePaste.Clip?
    private var again: DispatchWorkItem?
    private var saidRefused = false

    /// `tell`: called on any thread, with everything but `.changed`.
    init(_ end: FilePaste.End, limits: FileLimits, tell: @escaping (FilePaste.Event) -> Void) {
        let event = Forward(tell)
        self.event = event
        paste = FilePaste(end, limits: limits) { event.say($0) }
        mount = PasteMount(paste)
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

    /// Main thread: something else is on the other computer's clipboard.
    private func changed() {
        again?.cancel()
        guard let clip = paste.current else {
            shown = nil
            sync?.promise { nil }
            return mount.release()  // programs that wait for the connection still have it for a while
        }
        guard let sync else { return }
        mount.prepare { [weak self, weak sync] ready in
            guard ready else { return DispatchQueue.main.async { self?.refusedByMacOS() } }
            DispatchQueue.main.async {
                guard let self else { return }
                // The same once more, only if the person hasn't copied anything else here.
                sync?.promise(again: self.shown == clip) { self.promise(clip) }
                self.shown = clip
            }
        }
    }

    private func refusedByMacOS() {
        guard !saidRefused else { return }
        saidRefused = true
        log("files: macOS didn't mount the folder for copied files, so they can't be pasted here")
        if paste.end == .viewer { tell(.failed(Self.refused)) }
    }

    /// By now something newer may have been copied.
    private func promise(_ clip: FilePaste.Clip) -> PastePromise? {
        guard paste.current == clip else { return nil }
        return PastePromise(count: clip.items) { [weak self] in self?.files(clip) }
    }

    /// Main thread: a program pastes.
    private func files(_ clip: FilePaste.Clip) -> [URL]? {
        switch mount.files(clip, wait: Self.patience) {
        case let .success(urls): return urls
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
