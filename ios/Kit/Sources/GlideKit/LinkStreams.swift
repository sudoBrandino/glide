import CoreGraphics
import Foundation
import GlideCore

/// Another display of the same computer, beside the one of the session's own window (PROTOCOL.md §13).
public struct ExtraDisplay: Equatable, Sendable, Identifiable {
    /// The same through lost connections, and never used again.
    public let id: Int
    /// 0 while there is no connection.
    public var display: UInt32
    public var name: String
    /// nil: no picture is coming now.
    public var video: VideoConfig?
    /// Why there is none, if the other computer said so. Glide asks again by itself.
    public var trouble: Trouble?

    public struct Trouble: Equatable, Sendable {
        public var title: String, detail: String
        public init(title: String, detail: String) { (self.title, self.detail) = (title, detail) }
    }
}

/// Where the picture of such a display goes. Everything is called on the session's queue.
public struct ExtraOutput: Sendable {
    /// Why it is over. The number isn't used again.
    public enum End: Equatable, Sendable {
        /// `SessionLink.closeExtraDisplay`.
        case closed
        /// The session's own window shows that display now.
        case taken
        /// The display isn't there any more.
        case unplugged
        /// It couldn't be opened: shown already, not there, or more than the other computer can send.
        case refused
        /// The session is over.
        case over
    }

    /// A decoder of its own, for each time that the picture begins. As `SessionLink.makeVideo`.
    public var makeVideo: @Sendable (_ failed: @escaping @Sendable (String) -> Void) -> LinkVideo? = { _ in nil }
    public var onCursor: @Sendable (SessionLink.Cursor) -> Void = { _ in }
    /// As `SessionLink.onHostPointer`.
    public var onHostPointer: @Sendable (CGPoint) -> Void = { _ in }
    /// A drag that began in another window goes on here.
    public var onDragged: @Sendable (CGPoint) -> Void = { _ in }
    public var onEnd: @Sendable (End) -> Void = { _ in }
    public init() {}
}

extension LinkState {
    /// There are other displays, and the computer can send them at the same time.
    public var offersExtraDisplays: Bool { phase == .streaming && streamCapsMax > 0 && displays?.offersChoice == true }
    /// One more would be sent.
    public var hasRoomForExtraDisplay: Bool { offersExtraDisplays && extras.count < Int(streamCapsMax) }
    /// The displays that can be shown beside the session's own.
    public var otherDisplays: [DisplayDescriptor] { displays.map { d in d.list.filter { $0.id != d.streamed } } ?? [] }
    /// The window that shows a display beside the session's own.
    public func extra(showing display: UInt32) -> ExtraDisplay? { display == 0 ? nil : extras.first { $0.display == display } }
}

/// The displays beside the main one: which streams the host is asked for (`ViewerPanes`), and a decoder and a UDP path for
/// each, so that one that stands still doesn't hold up another. Nothing is asked for until somebody opens one. For
/// `SessionLink`, on its queue.
final class LinkStreams: @unchecked Sendable {
    typealias Pane = ViewerPanes.Pane

    /// What they need of a connection.
    struct Line {
        var send: (ClientMessage) -> Void
        /// nil: the pictures don't go over UDP.
        var udp: (_ stream: UInt8) -> UdpViewer?
        var hostIP: () -> String?
        var host: () -> HostType
    }

    private final class Feed: @unchecked Sendable {
        let id: Int, output: ExtraOutput
        var name = ""
        /// In this connection, or the last one.
        var display: UInt32
        var size: PictureSize
        var isShown = true
        /// Where the pointer was last, for a wheel or a tap that says no place.
        var at = CGPoint(x: 0.5, y: 0.5)
        // While its stream is asked for or open:
        var stream: UInt8?
        /// Tells what still comes from an earlier decoder or path.
        var run = 0
        var video: LinkVideo?
        var udp: UdpViewer?
        var config: VideoConfig?
        var sentSize: (w: Int, h: Int)?
        var askedAt = -Double.infinity

        init(_ id: Int, _ display: UInt32, _ size: PictureSize, _ output: ExtraOutput) { (self.id, self.display, self.size, self.output) = (id, display, size, output) }
    }

    private let queue: DispatchQueue
    private let resolution: StreamResolution
    private var panes = ViewerPanes(onlyChosen: true)
    private var feeds: [Int: Feed] = [:]
    private var line: Line?
    private var displays: ViewerDisplays?
    private(set) var max: UInt8 = 0
    /// The size of the main picture.
    var mainSize: () -> (w: Int, h: Int) = { (0, 0) }
    /// `list` or `max` may have changed.
    var onChange: () -> Void = {}
    var onMainCursor: (SessionLink.Cursor) -> Void = { _ in }
    var onMainDragged: (CGPoint) -> Void = { _ in }
    /// A display went away, and its window with it.
    var onUnplugged: (_ name: String) -> Void = { _ in }
    var log: (String) -> Void = { _ in }

    /// The pointer is one for the session: it is drawn in the window whose display it is on.
    private var pointerIn = Pane.main, pointerShows = true
    private var mainAt = CGPoint(x: 0.5, y: 0.5)
    /// The last shape: a new window gets it, too.
    private var shape = SessionLink.Cursor.standard

    init(queue: DispatchQueue, resolution: StreamResolution) {
        self.queue = queue
        self.resolution = resolution
    }

    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }

    var isEmpty: Bool { feeds.isEmpty }
    var areShown: Bool { feeds.values.contains { $0.isShown } }
    func has(_ id: Int) -> Bool { feeds[id] != nil }
    func isShown(_ id: Int) -> Bool { feeds[id]?.isShown == true }

    var list: [ExtraDisplay] {
        feeds.values.sorted { $0.id < $1.id }.map { f in
            let t = line.flatMap { panes.trouble(f.id, host: $0.host()) }
            return ExtraDisplay(id: f.id, display: panes.display(of: .side(f.id)), name: f.name, video: f.config, trouble: t.map { .init(title: $0.title, detail: $0.detail) })
        }
    }

    // MARK: The connection

    func connected(_ l: Line) {
        line = l
        (pointerIn, pointerShows, shape) = (.main, true, .standard)
        for f in feeds.values { f.output.onCursor(.standard) }
        showPointer()
    }

    /// The windows stay for the next connection. Neither this nor `end` calls `onChange`.
    func lost() {
        guard line != nil else { return }
        line = nil
        max = 0
        displays = nil
        panes.lost()
        for f in feeds.values { stop(f) }
    }

    /// The session is over.
    func end() {
        lost()
        let all = feeds.values
        feeds = [:]
        panes.openMain()
        for f in all { _ = panes.close(.side(f.id)) }
        pointerIn = .main
        for f in all { f.output.onEnd(.over) }
    }

    /// `main`: the display that the session's own window shows, or is about to.
    func onDisplays(main: UInt32, _ d: ViewerDisplays) {
        displays = d
        panes.onDisplays(streamed: main, d.list)
        settle()
    }

    func heard(_ m: StreamMessage) {
        switch m {
        case let .data(n, inner):
            if let f = feeds.values.first(where: { $0.stream == n }) { received(inner, f) }
            return
        case let .caps(max):
            self.max = max
            panes.onCaps(max)
        case let .state(n, open, display, reason):
            if let words = panes.onState(stream: n, open: open, display: display, reason: reason, nowUs: hostTimeMicros()) { log(words) }
            if !open, n != 0, let f = feeds.values.first(where: { $0.stream == n }) { stop(f) }
        case .open, .close, .focus: return
        }
        settle()
    }

    // MARK: From the app

    func open(_ display: UInt32, as id: Int, pixels: CGSize, _ output: ExtraOutput) {
        guard line != nil, feeds[id] == nil, panes.open(display, as: id) else { return output.onEnd(.refused) }
        feeds[id] = Feed(id, display, PictureSize(pixels: pixels, resolution: resolution), output)
        output.onCursor(shape)
        output.onCursor(.visible(pointerShows && pointerIn == .side(id)))
        settle()
    }

    func close(_ id: Int) {
        guard let f = feeds.removeValue(forKey: id) else { return }
        // Without another window the main one is the session's.
        if panes.panes == [.side(id)] { panes.openMain() }
        _ = panes.close(.side(id))
        stop(f)
        pointerLeft(.side(id))
        f.output.onEnd(.closed)
        settle()
    }

    /// No pictures for a window that nobody sees.
    func show(_ id: Int, _ on: Bool) {
        guard let f = feeds[id], f.isShown != on else { return }
        f.isShown = on
        if !on {
            panes.hide(id)
            stop(f)
        }
        settle()
    }

    func showMain(_ on: Bool) {
        if on { panes.openMain() } else { _ = panes.close(.main) }
        settle()
    }

    func focus(_ id: Int?) {
        guard let id else { panes.focus(.main); return settle() }
        guard feeds[id] != nil else { return }
        panes.focus(.side(id))
        settle()
    }

    func setPixels(_ id: Int, _ s: CGSize) { change(id) { $0.setScreen(s) } }
    func setZoom(_ id: Int, _ z: CGFloat) { change(id) { $0.setZoom(z, now: now) } }

    private func change(_ id: Int, _ body: (inout PictureSize) -> Void) {
        guard let f = feeds[id] else { return }
        body(&f.size)
        settle()
    }

    /// The person wants whole new pictures.
    func refresh() { for f in feeds.values where f.stream != nil { requestKeyframe(f) } }

    /// Once a second.
    func tick() {
        guard line != nil, !feeds.isEmpty else { return }
        for f in feeds.values {
            f.size.tick(now)
            if f.video?.needsKeyframe == true { failed(f, "it was too slow") }
        }
        settle()
    }

    // MARK: The pointer

    /// `CursorPos`: the newest one counts, whichever stream it was for. nil = the main one.
    func hostPointer(_ p: CGPoint?, visible: Bool, in pane: Pane = .main) {
        if let p { put(p, in: pane) }
        guard pointerIn != pane || pointerShows != visible else { return }
        (pointerIn, pointerShows) = (pane, visible)
        showPointer()
    }

    func cursor(_ s: ViewerCursorCache.Shape) {
        let c = SessionLink.Cursor.shape(w: s.w, h: s.h, hotX: s.hotX, hotY: s.hotY, bgra: s.bgra)
        shape = c
        onMainCursor(c)
        for f in feeds.values { f.output.onCursor(c) }
    }

    private func showPointer() {
        onMainCursor(.visible(pointerShows && (feeds.isEmpty || pointerIn == .main)))
        for f in feeds.values { f.output.onCursor(.visible(pointerShows && pointerIn == .side(f.id))) }
    }

    /// That window is gone.
    private func pointerLeft(_ pane: Pane) {
        guard pointerIn == pane else { return }
        pointerIn = .main
        showPointer()
    }

    private func put(_ p: CGPoint, in pane: Pane) {
        if case let .side(id) = pane { feeds[id]?.at = p } else { mainAt = p }
    }

    /// Where a position over the picture of `pane` goes: during a drag it can be outside, and is then on the display beside
    /// it, if that has a stream (`DisplayDesk.cross`). nil = there is no picture that could be meant.
    func place(_ x: Float, _ y: Float, from pane: Pane) -> (stream: UInt8, x: Float, y: Float)? {
        guard !feeds.isEmpty else {
            guard pane == .main else { return nil }
            mainAt = CGPoint(x: CGFloat(x), y: CGFloat(y))
            return (0, x, y)
        }
        guard x.isFinite, y.isFinite, let to = panes.position(from: pane, x: Double(x), y: Double(y)) else { return nil }
        let there: Pane = to.stream == 0 ? .main : feeds.values.first { $0.stream == to.stream }.map { .side($0.id) } ?? pane
        let p = CGPoint(x: to.x, y: to.y), comes = pointerIn != there
        pointerIn = there
        put(p, in: there)
        if there != pane { if case let .side(id) = there { feeds[id]?.output.onDragged(p) } else { onMainDragged(p) } }
        if comes { showPointer() }
        return (to.stream, Float(to.x), Float(to.y))
    }

    /// A wheel or a button has no place of its own: the pointer may still be on another window's display.
    func bringPointer(to pane: Pane) -> (stream: UInt8, x: Float, y: Float)? {
        guard !feeds.isEmpty, pointerIn != pane else { return nil }
        let p: CGPoint
        if case let .side(id) = pane { p = feeds[id]?.at ?? CGPoint(x: 0.5, y: 0.5) } else { p = mainAt }
        return place(Float(p.x), Float(p.y), from: pane)
    }

    /// The stream of a window; nil = it has none now.
    func stream(of pane: Pane) -> UInt8? { panes.stream(of: pane) }

    // MARK: Streams

    /// Opens and closes until everything is as it should be.
    private func settle() {
        for f in feeds.values where !panes.sides.contains(f.id) {
            feeds[f.id] = nil
            stop(f)
            let taken = panes.display(of: .main) == f.display
            log("the window of “\(f.name)” closes: \(taken ? "the session's own shows that display" : "the display went away")")
            pointerLeft(.side(f.id))
            f.output.onEnd(taken ? .taken : .unplugged)
            if !taken { onUnplugged(f.name) }
        }
        for f in feeds.values {
            let id = panes.display(of: .side(f.id))
            if id != 0, let displays, let d = displays.list.first(where: { $0.id == id }) {
                (f.display, f.name) = (id, displays.shortName(id))
                f.size.setDisplay(pixelWidth: Int(d.pixelWidth), now: now)
            }
            let s = f.size.request
            if f.isShown { panes.viewed(f.id, w: s.w, h: s.h) }
        }
        if let line {
            for m in panes.next(view: mainSize(), nowUs: hostTimeMicros()) {
                if case let .open(n, _, w, h) = m, n != 0, let f = panes.side(byStream: n).flatMap({ feeds[$0] }) { start(f, n, (Int(w), Int(h)), line) }
                line.send(.stream(m))
            }
            for f in feeds.values {
                let s = f.size.request
                guard let n = panes.stream(of: .side(f.id)), n == f.stream, let old = f.sentSize, old != s else { continue }
                f.sentSize = s
                log("display \(f.name): view size \(s.w)x\(s.h)")
                send(.viewSize(w: UInt16(clamping: s.w), h: UInt16(clamping: s.h)), to: n)
            }
        }
        onChange()
    }

    /// Before the host is asked for it: whatever comes finds its decoder.
    private func start(_ f: Feed, _ n: UInt8, _ size: (w: Int, h: Int), _ line: Line) {
        stop(f)
        let run = f.run
        (f.stream, f.sentSize) = (n, size)
        f.video = f.output.makeVideo { [weak self, weak f, queue] why in
            queue.async { [weak self, weak f] in if let self, let f, f.run == run { self.failed(f, why) } }
        }
        // It never holds up the connection that the other displays come through.
        f.video?.mayWait = false
        f.udp = line.udp(n)
        f.udp?.onFrame = { [weak self, weak f] d in if let self, let f, f.run == run { self.handle(d, f) } }
    }

    private func stop(_ f: Feed) {
        f.run += 1
        f.video?.invalidate()
        f.udp?.stop()
        (f.stream, f.video, f.udp, f.config, f.sentSize) = (nil, nil, nil, nil, nil)
    }

    private func received(_ d: Data, _ f: Feed) {
        // A frame that was still on its way when the video moved to UDP.
        if d.first == 0x40, f.udp?.active == true { return }
        handle(d, f)
    }

    private func handle(_ d: Data, _ f: Feed) {
        guard let m = try? HostMessage.decode(d) else {
            if let t = d.first, t == UdpPathMessage.offerType || t == UdpPathMessage.videoPathType { f.udp?.malformed(type: t) }
            return
        }
        switch m {
        case let .videoFrame(_, _, keyframe, _, sharp, _, data):
            guard f.config != nil, !sharp else { return }
            f.video?.decode(data, keyframe: keyframe, FrameArrival(capturedUs: nil, receivedUs: hostTimeMicros()))
        case let .videoConfig(cfg):
            f.udp?.config()  // hands over the last frames before this one
            f.video?.reset(codec: cfg.codec)
            f.config = cfg
            if let n = f.stream { _ = panes.onPicture(stream: n) }
            onChange()
        case let .cursorPos(x, y, visible):
            let p = x.isFinite && y.isFinite ? CGPoint(x: CGFloat(x), y: CGFloat(y)) : nil
            hostPointer(p, visible: visible, in: .side(f.id))
            if let p { f.output.onHostPointer(p) }
        case let .udp(p): f.udp?.handle(p, hostIP: line?.hostIP())
        default: break
        }
    }

    private func failed(_ f: Feed, _ why: String) {
        guard f.stream != nil, now - f.askedAt > 0.5 else { return }
        log("display \(f.name): \(why); asking for a whole picture")
        requestKeyframe(f)
    }

    private func requestKeyframe(_ f: Feed) {
        f.askedAt = now
        if let n = f.stream { send(.requestKeyframe, to: n) }
    }

    private func send(_ m: ClientMessage, to stream: UInt8) { line?.send(m.about(stream)) }
}

extension ClientMessage {
    /// The message for a display's stream: as it is for the main one, else in a `StreamData`.
    func about(_ stream: UInt8) -> ClientMessage { stream == 0 ? self : .stream(.data(stream: stream, inner: encoded)) }
}
