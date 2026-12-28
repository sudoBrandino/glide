import Foundation

/// The windows of a session (PROTOCOL.md §13): the main stream's, and with *Show All Displays* one for
/// every other display of the host. This decides which there should be and which streams the host is
/// asked for; `ViewerSession` opens and closes them. The same rules as windows/src/viewer/panes.rs.
///
/// On an iPhone or iPad (`onlyChosen`) no display gets a window by itself, only those that somebody asks
/// for (`open`), and one that can't be seen has no stream (`hide`). GlideKit's `LinkStreams` does the rest there.
public struct ViewerPanes {
    /// One of the session's windows. A side window keeps its number across reconnects.
    public enum Pane: Hashable, Sendable { case main, side(Int) }

    /// How long to wait before a display that couldn't be shown is asked for again, at first and at most.
    static let againUs: UInt64 = 10_000_000, againMaxUs: UInt64 = 60_000_000
    /// The next list of displays says what happened to one that is gone, or moved to another stream.
    /// Should none come:
    static let noListUs: UInt64 = 2_000_000

    /// The main stream, as the host has it.
    private enum Main { case on, pausing, paused, resuming }

    /// Why a display isn't shown.
    private struct Trouble { var reason: StreamMessage.Reason, again: UInt64, wait: UInt64 }

    private struct Side {
        let id: Int
        var who: DisplayIdentity
        /// Its id in this connection; 0 = no list yet.
        var display: UInt32
        /// Asked for, or open.
        var stream: UInt8?
        /// The host said that it is open.
        var open = false
        /// Its window is there, and this large (pixels).
        var view: (w: Int, h: Int)?
        var trouble: Trouble?
    }

    /// The user wants every display.
    public private(set) var on = false
    private let onlyChosen: Bool
    /// How many extra streams the connected host sends; 0 = it can't, or there is no connection.
    private var max: UInt8 = 0
    /// This connection's displays, once they came.
    private var list: [DisplayDescriptor]?
    private var main = Main.on
    /// The main window is there.
    public private(set) var mainOpen = true
    /// The display it shows, or showed last.
    private var mainDisplay: UInt32 = 0
    private var extras: [Side] = []
    private var nextId = 1
    /// Displays whose windows the user closed, until the session ends or they are asked for.
    private var closed: [DisplayIdentity] = []
    /// Streams to close whose window is gone, and those the host has yet to end.
    private var leaving: [UInt8] = [], ending: [UInt8] = []
    /// The window in use, and which stream the host was told last.
    public private(set) var front = Pane.main
    private var told: UInt8 = 0

    public init(on: Bool = false) { (self.on, onlyChosen) = (on, false) }
    /// A display gets a window only when somebody asks for it.
    public init(onlyChosen: Bool) { (on, self.onlyChosen) = (onlyChosen, onlyChosen) }

    // MARK: What the windows need to know

    /// The host can show several displays at once, and has them.
    public var possible: Bool { max > 0 && (list?.count ?? 0) >= 2 }
    /// One display is shown and no others are about to be: the host may fit that one to this screen (§3.3).
    public var showsOne: Bool { !on || list != nil && mainOpen && single }
    /// There is only one window now.
    public var single: Bool { extras.isEmpty }
    /// The other windows there should be.
    public var sides: [Int] { extras.map(\.id) }
    /// All windows, the main one first.
    public var panes: [Pane] { (mainOpen ? [.main] : []) + extras.map { .side($0.id) } }

    private func side(_ id: Int) -> Side? { extras.first { $0.id == id } }

    /// The display a window shows; 0 = none that is known.
    public func display(of p: Pane) -> UInt32 {
        switch p {
        case .main: return mainDisplay
        case let .side(id): return side(id)?.display ?? 0
        }
    }

    /// A side window's display, also when it isn't in a list now.
    public func name(of id: Int) -> String? { side(id)?.who.name }

    /// The window that shows a display.
    public func pane(of display: UInt32) -> Pane? {
        guard display != 0 else { return nil }
        if mainOpen, display == mainDisplay { return .main }
        return extras.first { $0.display == display }.map { .side($0.id) }
    }

    /// The side window of an open or asked-for stream.
    public func side(byStream n: UInt8) -> Int? { extras.first { $0.stream == n }?.id }

    /// The stream a window's messages go to; nil = it has no picture now.
    public func stream(of p: Pane) -> UInt8? {
        switch p {
        case .main: return main == .on ? 0 : nil
        case let .side(id): return side(id).flatMap { $0.open ? $0.stream : nil }
        }
    }

    /// The displays with a picture and the streams they come from.
    private var shown: [(display: UInt32, stream: UInt8)] {
        var all: [(display: UInt32, stream: UInt8)] = []
        if mainOpen && main == .on { all.append((mainDisplay, 0)) }
        for e in extras where e.open { if let s = e.stream { all.append((e.display, s)) } }
        return all.filter { $0.display != 0 }
    }

    /// Where a pointer position goes that was measured over `from`'s picture: stream and position
    /// there. During a drag it may be outside, and lands on the display beside it. nil = that window
    /// has no picture.
    public func position(from: Pane, x: Double, y: Double) -> (stream: UInt8, x: Double, y: Double)? {
        guard let stream = stream(of: from) else { return nil }
        let display = display(of: from), shown = shown
        let to = DisplayDesk.cross(list ?? [], shown: { d in shown.contains { $0.display == d } }, from: .init(display: display, x: x, y: y))
        guard to.display != display else { return (stream, to.x, to.y) }
        return shown.first { $0.display == to.display }.map { ($0.stream, to.x, to.y) }
    }

    /// The windows and where their displays are on the desk, for full screen.
    public var places: [(pane: Pane, place: DisplayDesk.Place?)] {
        panes.map { p in
            let id = display(of: p)
            return (p, list?.first { $0.id == id }?.frame)
        }
    }

    // MARK: What the user does

    /// *Show All Displays*.
    public mutating func turn(_ on: Bool) {
        self.on = on
        closed = []
        arrange()
    }

    /// The user closes a window. False = it is the last one: that ends the session.
    public mutating func close(_ p: Pane) -> Bool {
        guard extras.count + (mainOpen ? 1 : 0) > 1 else { return false }
        switch p {
        case .main:
            mainOpen = false
            if let d = list?.first(where: { $0.id == mainDisplay }) { closed.append(d.identity) }
        case let .side(id):
            guard let i = extras.firstIndex(where: { $0.id == id }) else { return true }
            closed.append(extras[i].who)
            drop(i)
        }
        if front == p { front = mainOpen ? .main : .side(extras[0].id) }
        return true
    }

    /// The user wants to see a display while all are shown: the window it is in, which may be a new one.
    public mutating func show(_ display: UInt32) -> Pane? {
        if let p = pane(of: display) { return p }
        guard let list, let d = list.first(where: { $0.id == display }) else { return nil }
        closed.removeAll { $0.match(in: list) == display || $0 == d.identity }
        if display == mainDisplay { mainOpen = true }
        arrange()
        return pane(of: display)
    }

    /// With `onlyChosen`: a window for one more display. `id` is a number that no other side window has had. False = it
    /// has a window already, isn't there, or the host can't send more.
    public mutating func open(_ display: UInt32, as id: Int) -> Bool {
        guard onlyChosen, max > 0, extras.count < Int(max), pane(of: display) == nil, let d = list?.first(where: { $0.id == display }) else { return false }
        extras.append(Side(id: id, who: d.identity, display: d.id))
        return true
    }

    /// The main window can be seen again.
    public mutating func openMain() { (mainOpen, closed) = (true, []) }

    /// A side window can't be seen: its stream ends until `viewed` says how large it is.
    public mutating func hide(_ id: Int) {
        guard let i = extras.firstIndex(where: { $0.id == id }) else { return }
        if let n = extras[i].stream { leaving.append(n) }
        (extras[i].stream, extras[i].open, extras[i].view, extras[i].trouble) = (nil, false, nil, nil)
    }

    /// The window in use.
    public mutating func focus(_ p: Pane) { front = p }

    /// A side window is there, and its picture this large.
    public mutating func viewed(_ id: Int, w: Int, h: Int) {
        if let i = extras.firstIndex(where: { $0.id == id }) { extras[i].view = (w, h) }
    }

    // MARK: What the host says

    /// StreamCaps.
    public mutating func onCaps(_ max: UInt8) { self.max = max; arrange() }

    /// Its displays, and which of them the main stream shows (0 = none).
    public mutating func onDisplays(streamed: UInt32, _ list: [DisplayDescriptor]) {
        self.list = list
        if streamed != 0 { mainDisplay = streamed }
        arrange()
    }

    /// StreamState. What to write in the log.
    public mutating func onState(stream: UInt8, open: Bool, display: UInt32, reason: UInt8, nowUs: UInt64) -> String? {
        if stream == 0 {
            main = open ? .on : .paused
            return "the main stream \(open ? "goes on" : "is paused")"
        }
        if !open {
            leaving.removeAll { $0 == stream }
            ending.removeAll { $0 == stream }
        }
        guard let i = extras.firstIndex(where: { $0.stream == stream }) else { return nil }
        if open {
            extras[i].open = true
            return "stream \(stream) shows display \(display)"
        }
        extras[i].open = false
        extras[i].stream = nil
        let why = StreamMessage.Reason(wire: reason), wait: UInt64
        switch why {
        case .asked: return nil
        case .noDisplay, .taken: wait = Self.noListUs
        case .full, .failed: wait = extras[i].trouble.map { min(Swift.max($0.wait * 2, Self.againUs), Self.againMaxUs) } ?? Self.againUs
        }
        extras[i].trouble = Trouble(reason: why, again: nowUs + wait, wait: wait)
        return "stream \(stream) ended: display \(display), reason \(reason)"
    }

    /// The first picture came: whatever was wrong is over. True if something was.
    public mutating func onPicture(stream: UInt8) -> Bool {
        guard let i = extras.firstIndex(where: { $0.stream == stream }), extras[i].trouble != nil else { return false }
        extras[i].trouble = nil
        return true
    }

    /// The connection ended. The windows stay for the next one, where only the main stream runs at first.
    public mutating func lost() {
        (max, list, main, told, leaving, ending) = (0, nil, .on, 0, [], [])
        for i in extras.indices {
            (extras[i].display, extras[i].stream, extras[i].open, extras[i].trouble) = (0, nil, false, nil)
        }
    }

    private mutating func drop(_ i: Int) {
        let e = extras.remove(at: i)
        if let n = e.stream { leaving.append(n) }
        if front == .side(e.id) { front = .main }
    }

    /// Which windows there should be, from what is known now.
    private mutating func arrange() {
        guard let list else { return }
        let several = on && max > 0
        if !several { mainOpen = true }
        // Each display once, also among equal ones that can't be told apart.
        var free = several ? list.filter { !(mainOpen && $0.id == mainDisplay) } : []
        var i = 0
        while i < extras.count {
            // In the same connection an id is always the same display.
            let id = extras[i].display != 0 ? extras[i].display : extras[i].who.match(in: free)
            guard let at = free.firstIndex(where: { $0.id == id }) else { drop(i); continue }
            let d = free.remove(at: at)
            (extras[i].display, extras[i].who) = (d.id, d.identity)
            i += 1
        }
        for c in closed {
            if let id = c.match(in: free) { free.removeAll { $0.id == id } }
        }
        for d in free where !onlyChosen && extras.count < Int(max) {
            extras.append(Side(id: nextId, who: d.identity, display: d.id))
            nextId += 1
        }
        // The other windows went away with their displays.
        if extras.isEmpty { mainOpen = true }
    }

    /// What the host has to hear now. `view` = the size of the main window's picture.
    public mutating func next(view: (w: Int, h: Int), nowUs: UInt64) -> [StreamMessage] {
        guard max > 0, list != nil else { return [] }
        var out = leaving.map { StreamMessage.close(stream: $0) }
        ending += leaving
        leaving = []
        if main == .on, !mainOpen {
            out.append(.close(stream: 0))
            main = .pausing
        } else if main == .paused, mainOpen {
            out.append(.open(stream: 0, display: 0, viewW: UInt16(clamping: view.w), viewH: UInt16(clamping: view.h)))
            main = .resuming
        }
        var used = extras.compactMap(\.stream) + ending
        for i in extras.indices {
            let e = extras[i]
            // Its window has to be there first, and say how large it is.
            guard e.stream == nil, e.display != 0, let v = e.view, v.w > 0, v.h > 0, used.count < Int(max),
                  nowUs >= e.trouble?.again ?? 0 else { continue }
            guard let n = (1...StreamMessage.maxStream).first(where: { !used.contains($0) }) else { break }
            used.append(n)
            extras[i].stream = n
            out.append(.open(stream: n, display: e.display, viewW: UInt16(clamping: v.w), viewH: UInt16(clamping: v.h)))
        }
        if let n = mainOpen || front != .main ? stream(of: front) : nil, n != told {
            told = n
            out.append(.focus(stream: n))
        }
        return out
    }

    /// Some display is to be asked for again later.
    public var waiting: Bool { extras.contains { $0.stream == nil } }

    /// What a side window says about its display: a headline and a line below. nil = nothing is wrong,
    /// or it will be known in a moment.
    public func trouble(_ id: Int, host: HostType) -> (title: String, detail: String)? {
        switch side(id)?.trouble?.reason {
        case .full?:
            return ("This display can’t be shown as well",
                    "The \(host.noun) can’t send more pictures at the same time. Close another display’s window to make room.")
        case .failed?:
            return ("This display can’t be shown right now", "The \(host.noun) couldn’t capture it. Glide tries again by itself.")
        default: return nil
        }
    }
}
