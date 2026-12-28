import Foundation
import GlideCore

// Every display at once (PROTOCOL.md §13): docs/stream-vectors.json, what may travel in a StreamData,
// how the displays share the encoder and the network, and the viewer's windows.

private func display(_ id: UInt32, x: Int32? = nil, w: UInt16 = 1000, h: UInt16 = 500, y: Int32 = 0, model: UInt32? = nil, serial: UInt32? = nil) -> DisplayDescriptor {
    DisplayDescriptor(id: id, x: x ?? (Int32(id) - 1) * 1000, y: y, width: w, height: h, pixelWidth: w, pixelHeight: h,
                      vendor: 7, model: model ?? id, serial: serial ?? id, name: model == nil ? "D\(id)" : "Same")
}

func streamTests(vectorsDir docs: URL) throws {
    print("every display at once:")
    guard let v = try JSONSerialization.jsonObject(with: Data(contentsOf: docs.appendingPathComponent("stream-vectors.json"))) as? [String: Any],
          let constants = v["constants"] as? [String: Any] else { return check(false, "stream vectors: file") }
    func list(_ k: String, _ d: [String: Any]? = nil) -> [[String: Any]] { (d ?? v)[k] as? [[String: Any]] ?? [] }
    func from(_ m: [String: Any]) -> StreamMessage.From { m["from_host"] as? Bool == true ? .host : .viewer }

    var bad: [String] = []
    for m in list("messages") {
        let name = m["name"] as? String ?? "?", d = Data(hex: m["hex"] as? String ?? "") ?? Data(), f = m["fields"] as? [String: Any] ?? [:]
        func n<T: FixedWidthInteger>(_ k: String) -> T { T(truncatingIfNeeded: (f[k] as? NSNumber)?.intValue ?? -1) }
        let want: StreamMessage?
        switch name {
        case "StreamCaps": want = .caps(max: n("max_streams"))
        case "StreamOpen": want = .open(stream: n("stream"), display: n("display_id"), viewW: n("view_w"), viewH: n("view_h"))
        case "StreamClose": want = .close(stream: n("stream"))
        case "StreamState": want = .state(stream: n("stream"), open: (f["open"] as? NSNumber)?.intValue == 1, display: n("display_id"), reason: n("reason"))
        case "StreamFocus": want = .focus(stream: n("stream"))
        case "StreamData": want = .data(stream: n("stream"), inner: Data(hex: f["inner"] as? String ?? "") ?? Data())
        default: want = nil
        }
        let got = try? StreamMessage.decode(d, from: from(m)), other = try? StreamMessage.decode(d, from: from(m) == .host ? .viewer : .host)
        if got == nil || got != want || got?.encoded != d || other != nil { bad.append(name) }
        // The same through the session's own messages.
        let whole = from(m) == .host ? (try? HostMessage.decode(d))?.encoded : (try? ClientMessage.decode(d))?.encoded
        if whole != d { bad.append(name + " as a message") }
    }
    check(bad.isEmpty && list("messages").count > 5, "stream vectors: messages \(bad)")
    let taken = list("bad_messages").filter { (try? StreamMessage.decode(Data(hex: $0["hex"] as? String ?? "") ?? Data(), from: from($0))) != nil }
    check(taken.isEmpty && list("bad_messages").count > 5, "stream vectors: messages to drop \(taken.map { $0["why"] ?? "" })")
    check((constants["cap_bit"] as? NSNumber).map { CodecCaps.streams.rawValue == 1 << $0.uint32Value } == true, "stream vectors: caps bit")

    var wrong: [String] = []
    for (side, key) in [(StreamMessage.From.host, "from_host"), (.viewer, "from_viewer")] {
        let allowed = Set((constants[key] as? [NSNumber] ?? []).map(\.uint8Value))
        for t in UInt8.min...UInt8.max {
            for n in [0, 1, 8, 73] {
                let m = StreamMessage.data(stream: 3, inner: Data([t] + [UInt8](repeating: 1, count: n))).encoded
                if ((try? StreamMessage.decode(m, from: side)) != nil) != allowed.contains(t) { wrong.append("\(key) \(t)") }
            }
        }
    }
    check(wrong.isEmpty, "a StreamData carries only what a display needs \(Set(wrong).sorted())")

    // A view-only session: a mouse move is input, wrapped or not.
    var look = CloudPermissions.full
    look.control = false
    let move = ClientMessage.stream(.data(stream: 1, inner: ClientMessage.mouseMove(x: 0.5, y: 0.5).encoded))
    let size = ClientMessage.stream(.data(stream: 1, inner: ClientMessage.viewSize(w: 800, h: 600).encoded))
    check(!ManagedPermissions.hostAccepts(move, look) && !ManagedPermissions.viewerMaySend(move, look), "view only: no pointer in a StreamData")
    check(ManagedPermissions.hostAccepts(size, look) && ManagedPermissions.hostAccepts(.stream(.open(stream: 1, display: 2, viewW: 1, viewH: 1)), look)
        && ManagedPermissions.hostAccepts(move, .full) && ManagedPermissions.viewerMaySend(move, .full), "view only: every display can be watched")

    // Whatever is wrapped follows the same rule as the plain message, also what never belongs in there.
    let plain: [ClientMessage] = [
        .mouseMove(x: 0.5, y: 0.5), .pen(PenState(flags: [.inRange, .touches], x: 0.5, y: 0.5, pressure: 32768)), .touch([TouchContact(id: 1, phase: .down, x: 0.5, y: 0.25, pressure: 0)]), .mouseButton(button: 0, down: true), .key(usage: 4, down: true),
        .mouseWheel(dx: 0, dy: 1), .mouseDelta(dx: 1, dy: 1), .setDisplayPreference(mode: 1), .scroll(precise: true, dx: 0, dy: 1), .viewSize(w: 800, h: 600), .requestKeyframe, .releaseAll,
    ]
    let differ = [CloudPermissions.full, look].flatMap { p in
        plain.filter { m in
            let w = ClientMessage.stream(.data(stream: 1, inner: m.encoded))
            return ManagedPermissions.hostAccepts(w, p) != ManagedPermissions.hostAccepts(m, p) || ManagedPermissions.viewerMaySend(w, p) != ManagedPermissions.viewerMaySend(m, p)
        }
    }
    check(differ.isEmpty && !ManagedPermissions.hostAccepts(plain[1], look), "wrapped messages follow the same rules as plain ones \(differ)")
    let nested = ClientMessage.stream(.data(stream: 1, inner: size.encoded)), junk = ClientMessage.stream(.data(stream: 1, inner: Data([0x1C, 1])))
    check(![nested, junk].contains { ManagedPermissions.hostAccepts($0, .full) || ManagedPermissions.viewerMaySend($0, .full) }, "nothing in a StreamData that can't be read")

    let desk = (v["desk"] as? [[NSNumber]] ?? []).map { d in
        display(d[0].uint32Value, x: d[1].int32Value, w: d[3].uint16Value, h: d[4].uint16Value, y: d[2].int32Value)
    }
    let crossed = list("cross").filter { c in
        let shown = Set((c["shown"] as? [NSNumber] ?? []).map(\.uint32Value))
        func f(_ k: String) -> Double { (c[k] as? NSNumber)?.doubleValue ?? .nan }
        let to = DisplayDesk.cross(desk, shown: shown.contains, from: .init(display: UInt32(f("from")), x: f("x"), y: f("y")))
        return !(to.display == UInt32(f("to")) && abs(to.x - f("to_x")) < 1e-9 && abs(to.y - f("to_y")) < 1e-9)
    }
    check(crossed.isEmpty && !desk.isEmpty && list("cross").count > 5, "stream vectors: a drag crosses as on the real desk \(crossed.map { $0["what"] ?? "" })")

    func places(_ a: Any?) -> [DisplayDesk.Place] {
        (a as? [[NSNumber]] ?? []).map { .init(x: $0[0].intValue, y: $0[1].intValue, w: $0[2].intValue, h: $0[3].intValue) }
    }
    let arranged = list("arrange").filter { a in
        let want = (a["expect"] as? [Any] ?? []).map { ($0 as? NSNumber)?.intValue }
        return DisplayDesk.arrange(places(a["displays"]), on: places(a["monitors"])) != want
    }
    check(arranged.isEmpty && list("arrange").count > 5, "stream vectors: full screen keeps neighbours together \(arranged.map { $0["what"] ?? "" })")

    shareTests()
    paneTests()
}

private func shareTests() {
    let (w, h) = (3840, 2160), pixels = 3840 * 2160
    var s = StreamShare(budget: pixels * 100)
    for i in 0..<3 { s.set(UInt8(i), w: w, h: h, fps: 60) }
    let a = (0..<3).map { s.limit(UInt8($0), fps: 60).fps }
    s.focus(2)
    let b = (0..<3).map { s.limit(UInt8($0), fps: 60).fps }
    s.remove(2)
    check(a == [60, 20, 20] && b == [20, 20, 60] && s.limit(1, fps: 60).fps == 40, "share: the display in use goes first, the rest is even \(a) \(b)")

    s.remove(1)
    check(s.limit(0, fps: 240) == .init(fps: 240, step: 0) && StreamShare(budget: 1).fits(w: w, h: h), "share: the last one left has no limit")

    var f = StreamShare(budget: pixels * 45)
    f.set(0, w: w, h: h, fps: 60)
    let one = f.fits(w: w, h: h)
    f.set(1, w: w, h: h, fps: 60)
    let two = f.fits(w: w, h: h)
    f.set(2, w: w, h: h, fps: 60)
    check(one && two && !f.fits(w: w, h: h) && !f.fits(w: 1920, h: 1080), "share: a display is refused only when 15 fps for each are too much")
    check((0..<3).map { f.limit(UInt8($0), fps: 60).fps } == [60, 15, 15], "share: the one in use as if it were alone")

    var t = StreamShare(budget: .max / 4), now: UInt64 = 1_000_000
    t.set(0, w: w, h: h, fps: 60)
    func run(_ secs: Int, _ short: (Int) -> Bool) {
        for i in 0..<secs * 60 { now += 16_667; t.note(0, short: short(i), nowUs: now) }
    }
    run(10) { _ in true }
    check(t.limit(0, fps: 144) == .init(fps: 144, step: 0), "share: alone, a display gets everything")
    t.set(1, w: w, h: h, fps: 60)
    run(10) { $0 % 20 == 0 }
    check(t.limit(1, fps: 60) == .init(fps: 60, step: 0), "share: now and then a late picture is nothing")
    run(4) { _ in true }
    let low = t.limit(1, fps: 60)
    check(low == .init(fps: 7, step: 3) && t.limit(1, fps: 30).fps == 5 && t.limit(0, fps: 60).fps == 60, "share: the others slow down, down to an eighth")
    check(low.bps(80_000_000) == 10_000_000 && low.bps(8_000_000) == 2_000_000 && low.bps(1_000_000) == 1_000_000, "share: bitrates")
    run(6) { _ in false }
    let back = t.limit(1, fps: 60).step
    for _ in 0..<220 { now += 50_000; t.note(0, short: nil, nowUs: now) }
    check(back == 2 && t.limit(1, fps: 60).step == 0, "share: and come back when it's calm")
}

/// A session with a host that does what it is asked, and windows that open at once.
private struct PaneRig {
    var p: ViewerPanes
    var now: UInt64 = 1
    /// What the host sends: stream and display.
    var sent: [(stream: UInt8, display: UInt32)] = []
    var streamed: UInt32
    var focus: UInt8 = 0
    var problems = 0

    init(_ ids: [UInt32], on: Bool) {
        p = ViewerPanes(on: on)
        streamed = ids[0]
        connect(ids)
    }

    mutating func connect(_ ids: [UInt32]) {
        sent = [(0, streamed)]
        p.onCaps(7)
        list(ids)
    }

    mutating func list(_ ids: [UInt32]) { list(ids.map { display($0) }) }
    mutating func list(_ ds: [DisplayDescriptor]) {
        p.onDisplays(streamed: sent.first { $0.stream == 0 }?.display ?? 0, ds)
        run()
    }

    mutating func run() {
        while true {
            for s in p.sides { p.viewed(s, w: 800, h: 600) }
            let out = p.next(view: (640, 480), nowUs: now)
            if out.isEmpty { return }
            for m in out {
                switch m {
                case .open(stream: 0, _, _, _):
                    sent.append((0, streamed))
                    _ = p.onState(stream: 0, open: true, display: streamed, reason: 0, nowUs: now)
                case let .open(n, d, w, _):
                    if w != 800 || sent.contains(where: { $0.stream == n || $0.display == d }) { problems += 1 }
                    sent.append((n, d))
                    _ = p.onState(stream: n, open: true, display: d, reason: 0, nowUs: now)
                case let .close(n):
                    sent.removeAll { $0.stream == n }
                    _ = p.onState(stream: n, open: false, display: 0, reason: 0, nowUs: now)
                case let .focus(n): focus = n
                default: problems += 1
                }
            }
        }
    }

    var displays: [UInt32] { sent.map(\.display).sorted() }
}

private func paneTests() {
    var problems = 0
    // One window, unless the user wants all.
    var r = PaneRig([1, 2, 3], on: false)
    let first = r.p.possible && r.p.single && r.displays == [1]
    r.p.turn(true); r.run()
    let all = r.displays == [1, 2, 3] && r.p.sides.count == 2
    r.p.turn(false); r.run()
    check(first && all && r.displays == [1] && r.p.single, "windows: one, unless all are wanted")
    var old = ViewerPanes(on: true)
    old.onDisplays(streamed: 1, [display(1), display(2)])
    let one = PaneRig([1], on: true).p
    check(!one.possible && old.single && !old.possible && old.next(view: (1, 1), nowUs: 0).isEmpty, "windows: one display, or an older host: as ever")
    problems += r.problems

    // On an iPhone or iPad only what somebody asks for has a window, and a stream while it can be seen.
    r = PaneRig([1, 2, 3], on: false)
    r.p = ViewerPanes(onlyChosen: true)
    r.connect([1, 2, 3])
    var chosen = [r.displays == [1], !r.p.open(1, as: 7), !r.p.open(9, as: 7), r.p.open(3, as: 7), !r.p.open(3, as: 8)]
    r.run()
    chosen += [r.displays == [1, 3], r.p.sides == [7]]
    r.p.hide(7)
    for m in r.p.next(view: (640, 480), nowUs: r.now) { chosen.append(m == .close(stream: 1)); r.sent.removeAll { $0.stream == 1 } }
    _ = r.p.onState(stream: 1, open: false, display: 0, reason: 0, nowUs: r.now)
    chosen += [r.p.next(view: (640, 480), nowUs: r.now).isEmpty, r.p.sides == [7]]
    r.run()  // `viewed`: it can be seen again
    chosen.append(r.displays == [1, 3])
    _ = r.p.close(.main); r.run()
    chosen.append(r.displays == [3])
    r.p.openMain(); r.run()
    chosen.append(r.displays == [1, 3])
    r.p.lost(); r.connect([1, 2, 3])
    chosen += [r.displays == [1, 3], r.p.sides == [7]]
    r.streamed = 3
    r.p.onDisplays(streamed: 3, [display(1), display(2), display(3)])
    chosen.append(r.p.sides.isEmpty)
    check(!chosen.contains(false), "windows: only those that somebody asks for \(chosen)")
    problems += r.problems

    // The host may fit the display to this screen once it is certain that only that one is shown.
    var fits = [ViewerPanes().showsOne, !ViewerPanes(on: true).showsOne, one.showsOne, old.showsOne]
    r = PaneRig([1, 2], on: true)
    fits.append(!r.p.showsOne)
    _ = r.p.close(.main)
    fits.append(!r.p.showsOne)
    _ = r.p.show(1)
    _ = r.p.close(r.p.pane(of: 2)!)
    fits.append(r.p.showsOne)
    check(!fits.contains(false), "windows: whether only one display is shown \(fits)")

    // A closed window stays closed until it is asked for, also after a reconnect.
    r = PaneRig([1, 2, 3], on: true)
    let closes = r.p.close(r.p.pane(of: 2)!)
    r.run()
    let gone = r.displays == [1, 3]
    r.p.lost()
    let kept = r.p.sides.count == 1
    r.connect([1, 2, 3]); r.list([1, 2, 3, 4])
    let still = r.displays == [1, 3, 4]
    let shown = r.p.show(2) != nil && r.p.show(9) == nil
    r.run()
    check(closes && gone && kept && still && shown && r.displays == [1, 2, 3, 4], "windows: a closed one stays closed until it is asked for")
    problems += r.problems

    // The main window can be closed too; the last one is the session's.
    r = PaneRig([1, 2, 3], on: true)
    _ = r.p.close(.main); r.run()
    let without = !r.p.mainOpen && r.displays == [2, 3] && r.p.side(byStream: r.focus) != nil
    r.p.lost(); r.connect([1, 2, 3])
    let again = r.displays == [2, 3] && r.p.show(1) == .main
    r.run()
    let three = r.displays == [1, 2, 3]
    _ = r.p.close(.main); _ = r.p.close(r.p.pane(of: 2)!)
    let last = !r.p.close(r.p.pane(of: 3)!)
    r.run()
    r.list([1, 2])  // its display is unplugged: another window has to be there
    check(without && again && three && last && r.p.mainOpen && r.displays == [1], "windows: the main one can be closed as well")
    problems += r.problems

    // Displays come and go.
    r = PaneRig([1, 2], on: true)
    r.list([1, 2, 3])
    let came = r.displays == [1, 2, 3], pane = r.p.pane(of: 3)
    let two = r.sent.first { $0.display == 2 }!.stream
    r.sent.removeAll { $0.display == 2 }
    _ = r.p.onState(stream: two, open: false, display: 2, reason: 1, nowUs: r.now)
    r.run(); r.list([1, 3])
    let stays = r.displays == [1, 3] && r.p.pane(of: 3) == pane
    // The main stream moves to a display that another stream shows.
    let n = r.sent.first { $0.display == 3 }!.stream
    _ = r.p.onState(stream: n, open: false, display: 3, reason: 2, nowUs: r.now)
    (r.streamed, r.sent) = (3, [(0, 3)])
    r.list([3])
    let moved = r.p.single && r.p.pane(of: 3) == .main
    r.list([1, 3])
    check(came && stays && moved && r.displays == [1, 3], "windows: displays come and go")
    problems += r.problems

    // Equal displays each get a window.
    r = PaneRig([1], on: true)
    var equal = true
    for _ in 0..<2 {
        r.list([1, 2, 3].map { display($0, model: 1, serial: 0) })
        equal = equal && r.displays == [1, 2, 3]
        r.p.lost(); r.sent = [(0, 1)]; r.p.onCaps(7)
    }
    check(equal, "windows: equal displays each get one")
    problems += r.problems

    // A display that can't be shown is tried again later, and says so.
    var p = ViewerPanes(on: true)
    p.onCaps(7)
    p.onDisplays(streamed: 1, [display(1), display(2)])
    let side = p.sides[0]
    let early = p.next(view: (1, 1), nowUs: 0).isEmpty
    p.viewed(side, w: 800, h: 600)
    var now: UInt64 = 0, waits: [UInt64] = [], words = true
    for _ in 0..<5 {
        guard p.next(view: (1, 1), nowUs: now) == [.open(stream: 1, display: 2, viewW: 800, viewH: 600)] else { words = false; break }
        _ = p.onState(stream: 1, open: false, display: 2, reason: 4, nowUs: now)
        words = words && p.trouble(side, host: .mac)?.detail.contains("The Mac") == true && p.waiting
        let asked = now
        var probe = p
        while probe.next(view: (1, 1), nowUs: now).isEmpty { now += 1_000_000; probe = p }
        waits.append((now - asked) / 1_000_000)
    }
    _ = p.next(view: (1, 1), nowUs: now)
    _ = p.onState(stream: 1, open: true, display: 2, reason: 0, nowUs: now)
    check(early && words && waits == [10, 20, 40, 60, 60] && p.onPicture(stream: 1) && p.trouble(side, host: .mac) == nil,
          "windows: a display that can't be shown is tried again \(waits)")

    // A number is free when the host says so, and no more than the host takes.
    r = PaneRig([1, 2], on: true)
    _ = r.p.close(r.p.pane(of: 2)!); _ = r.p.show(2)
    r.p.viewed(r.p.sides[0], w: 800, h: 600)
    let out = r.p.next(view: (1, 1), nowUs: r.now)
    let numbered = out == [.close(stream: 1), .open(stream: 2, display: 2, viewW: 800, viewH: 600)]
    _ = r.p.onState(stream: 1, open: false, display: 2, reason: 0, nowUs: r.now)
    let unopened = r.p.stream(of: .side(r.p.sides[0])) == nil && r.p.side(byStream: 2) != nil
    var few = PaneRig([1], on: true)
    few.p.onCaps(2); few.list([1, 2, 3, 4, 5])
    check(numbered && unopened && few.displays.count == 3, "windows: stream numbers and the host's limit")

    // The pointer, and the window in use.
    r = PaneRig([1, 2], on: true)
    let b = r.p.pane(of: 2)!, bn = r.p.stream(of: b)!
    func at(_ from: ViewerPanes.Pane, _ x: Double) -> String { r.p.position(from: from, x: x, y: 0.5).map { "\($0.stream) \($0.x)" } ?? "-" }
    let spots = [at(b, 0.5), at(.main, 1.25), at(b, -0.25), at(b, 1.25)] == ["\(bn) 0.5", "\(bn) 0.25", "0 0.75", "\(bn) 1.0"]
    r.p.focus(b); r.run()
    let told = r.focus == bn
    _ = r.p.close(b); r.run()
    check(spots && told && r.focus == 0 && at(b, 0.5) == "-" && at(.main, 1.25) == "0 1.0", "windows: a drag goes on beside the window")
    check(problems == 0 && r.problems == 0, "windows: the host is never asked for something twice")
}
