import Foundation
import GlideCore

// Power commands, waking and the privacy screen (PROTOCOL.md §12): the shared vectors
// (docs/power-vectors.json, written by tools/glide_power.py) and the decisions of both sides.

private struct PowerVectors: Decodable {
    struct Fields: Decodable { let actions, flags, privacy, action, status, on, reason: UInt8?; let cards: [PowerCard]? }
    struct Message: Decodable { let name, hex: String; let fields: Fields }
    struct Refused: Decodable { let what, hex: String }
    struct Packet: Decodable { let mac, hex: String }
    struct Send: Decodable, Equatable { let mac, from, to: String }
    struct Waking: Decodable { let what: String; let networks: [String]; let cards: [PowerCard]; let send: [Send] }
    let messages: [Message], refused: [Refused], packets: [Packet], wake: [Waking]
}

func powerTests(vectorsDir: URL) throws {
    print("power, wake and privacy screen (§12):")
    let v = try JSONDecoder().decode(PowerVectors.self, from: Data(contentsOf: vectorsDir.appendingPathComponent("power-vectors.json")))
    check(CodecCaps.power.rawValue == 0x200_0000, "power: caps bit 25")
    var names = Set<String>()
    for m in v.messages {
        guard let bytes = Data(hex: m.hex) else { check(false, "power: \(m.name) hex"); continue }
        names.insert(m.name)
        let f = m.fields, longer = bytes + Data([1, 2])
        var ok = false
        switch m.name {
        case "PowerCaps":
            let want = PowerCaps(actions: f.actions!, flags: f.flags!, privacy: .init(rawValue: f.privacy!), cards: f.cards!)
            ok = HostMessage.powerCaps(want).encoded == bytes && [bytes, longer].allSatisfy {
                if case let .powerCaps(c)? = try? HostMessage.decode($0) { return c == want }
                return false
            }
        case "PowerResult":
            ok = HostMessage.powerResult(action: f.action!, status: f.status!).encoded == bytes && [bytes, longer].allSatisfy {
                if case let .powerResult(a, s)? = try? HostMessage.decode($0) { return a == f.action && s == f.status }
                return false
            }
        case "PrivacyState":
            ok = HostMessage.privacyState(on: f.on != 0, reason: f.reason!).encoded == bytes && [bytes, longer].allSatisfy {
                if case let .privacyState(on, r)? = try? HostMessage.decode($0) { return on == (f.on != 0) && r == f.reason }
                return false
            }
        case "PowerCommand":
            ok = ClientMessage.powerCommand(action: f.action!).encoded == bytes && [bytes, longer].allSatisfy {
                if case let .powerCommand(a)? = try? ClientMessage.decode($0) { return a == f.action }
                return false
            }
        case "PrivacySwitch":
            ok = ClientMessage.privacySwitch(on: f.on!).encoded == bytes && [bytes, longer].allSatisfy {
                if case let .privacySwitch(on)? = try? ClientMessage.decode($0) { return on == f.on }
                return false
            }
        default: break
        }
        check(ok, "power: \(m.name) \(m.hex)")
    }
    check(names.count == 5, "power: all five messages are in the vectors")
    for r in v.refused {
        let b = Data(hex: r.hex)!
        let fromViewer = b[0] == 0xD1 || b[0] == 0xD3
        check(fromViewer ? (try? ClientMessage.decode(b)) == nil : (try? HostMessage.decode(b)) == nil, "power: refused: \(r.what)")
    }
    for p in v.packets {
        check(PowerCard(mac: PowerCard.parse(mac: p.mac)!, ip: IPv4(0)).packet.hex == p.hex, "wake: packet for \(p.mac)")
    }
    for w in v.wake {
        let nets = w.networks.map { n -> WakeNetwork in
            let p = n.split(separator: "/")
            return WakeNetwork(ip: IPv4(String(p[0]))!, prefix: Int(p[1])!)
        }
        let got = Wake.plan(nets, w.cards).map { PowerVectors.Send(mac: $0.card.macText, from: "\($0.from)", to: "\($0.to)") }
        check(got == w.send, "wake: \(w.what)")
    }
    cardTests()
    wakerTests()
    hostPowerTests()
    privacyMachineTests()
    localInputTests()
}

private let card = PowerCard(mac: [2, 0, 0x5E, 0x10, 0x20, 0x30], kind: PowerCard.wired, wake: PowerCard.wakeOn, ip: IPv4("192.168.1.50")!)

private func cardTests() {
    let bad = ["", "02:00:5e:10:20", "02:00:5e:10:20:30:40", "2:0:5e:10:20:30", "0g:00:5e:10:20:30", "+2:00:5e:10:20:30"]
    check(PowerCard.parse(mac: "02-00-5E-10-20-30") == card.mac && bad.allSatisfy { PowerCard.parse(mac: $0) == nil }, "wake: card addresses")
    check(["", "1.2.3", "1.2.3.4.5", "1.2.3.256", "1.2.3.+4", "1..3.4"].allSatisfy { IPv4($0) == nil } && "\(IPv4("10.0.0.255")!)" == "10.0.0.255", "wake: IPv4 addresses")
    // As in viewer.json, where the Windows and Linux viewers write the same.
    let json = #"[{"ip":"192.168.1.50","kind":1,"mac":"02:00:5e:10:20:30","wake":1},{"mac":"new form"},{"mac":"02:00:5e:10:20:30"}]"#
    check((try? JSONDecoder().decode(PowerCards.self, from: Data(json.utf8)))?.cards == [card], "wake: an entry in another form is left out")
    let back = (try? JSONEncoder().encode(PowerCards([card]))).flatMap { try? JSONDecoder().decode(PowerCards.self, from: $0) }
    check(back?.cards == [card], "wake: cards are saved and read back")
    func c(_ n: UInt8, _ kind: UInt8, _ ip: String) -> PowerCard { PowerCard(mac: [2, 0, 0, 0, 0, n], kind: kind, ip: IPv4(ip)!) }
    let all = [c(1, 0, "10.0.0.1"), c(2, 2, "10.0.0.2"), c(3, 1, "169.254.0.3"), c(4, 1, "10.0.0.4"), c(5, 1, "10.0.0.5"), c(6, 2, "10.0.0.6"),
               PowerCard(mac: [0, 0, 0, 0, 0, 0], kind: 1, ip: IPv4("10.0.0.7")!)]
    check(PowerCard.best(all).map { $0.mac[5] } == [4, 5, 2, 6], "wake: a host names its best cards")
    check(WakeNetwork(ip: IPv4("10.1.2.3")!, mask: IPv4("255.255.0.0")!) == WakeNetwork(ip: IPv4("10.1.2.3")!, prefix: 16), "wake: prefix of a mask")
    check(Wake.send([]) != nil, "wake: nothing to send is said")
    check(!Wake.networks().contains { $0.ip.value >> 24 == 127 }, "wake: loopback is no network")
    let off = PowerCard(mac: card.mac, kind: 1, wake: PowerCard.wakeOff, ip: card.ip), wifi = PowerCard(mac: card.mac, kind: 2, ip: card.ip)
    check(Wake.advice([off]).contains("turned off on that computer") && Wake.advice([wifi]).contains("Wi-Fi") && Wake.advice([card, off]).contains("switched off"),
          "wake: why it may not work")
    check(WakeSetting.parse("System-wide power settings:\n womp                 1\n") == true && WakeSetting.parse(" womp 0") == false && WakeSetting.parse(" sleep 1") == nil, "wake: pmset")
}

private func wakerTests() {
    var w = Waker(now: 100)
    check(!w.tick(now: 101.9) && w.phase == .waiting, "waker: the computer may answer yet")
    check(w.tick(now: 102) && w.phase == .waking && !w.tick(now: 103) && w.tick(now: 107), "waker: every five seconds")
    var sent = 0
    for t in stride(from: 108.0, through: 300, by: 1) where w.tick(now: t) { sent += 1 }
    check(w.phase == .gaveUp && (16...17).contains(sent), "waker: gives up after 90 seconds")
}

private func hostPowerTests() {
    let full = PowerCaps(actions: 0b11111, flags: PowerCaps.unlocks, privacy: [.available, .ignoresLocal, .locks], cards: [card])
    var p = HostPower()
    p.connected()
    check(p.menu == nil, "power menu: nothing before the host offers it")
    p.offered(full, near: true)
    check(p.menu?.actions.map(\.action) == PowerAction.allCases && p.menu?.actions.map(\.asks) == [false, false, true, true, true] && p.menu?.hidden == false,
          "power menu: what the host offers, and what asks first")
    check(p.chosen(.sleep, on: "Studio", .mac).question == nil && p.chosen(.restart, on: "Studio", .mac).question?.title == "Restart “Studio”?", "power: questions")
    var locked = HostPower(); locked.connected()
    locked.offered(PowerCaps(actions: 1), near: true)
    check(locked.chosen(.lock, on: "PC", .mac).question?.text.contains("can't unlock it from here") == true && locked.menu?.hidden == nil, "power: lock asks when it can't be unlocked from here")

    var far = HostPower(); far.connected()
    far.offered(full, near: false)
    check(far.menu?.actions.map(\.asks) == [false, true, true, true, true] && !far.wakes && p.wakes
          && far.chosen(.sleep, on: "Studio", .mac).question?.text.contains("only from the same network") == true
          && far.chosen(.shutDown, on: "Studio", .mac).question?.text.hasSuffix("Somebody has to switch it on again.") == true,
          "power: from another network, says that it can't be woken from here")
    check([PowerAction.signOut, .restart, .shutDown].allSatisfy { p.chosen($0, on: "PC", .linux).question?.text.contains("closed without a question") == true
          && p.chosen($0, on: "PC", .windows).question?.text.contains("asked to close") == true }, "power: on Linux nothing can stop it")

    func sends(_ m: ClientMessage?, _ hex: String) -> Bool { m?.encoded.hex == hex }
    let needsSomebody = { (p: HostPower) in p.chosen(.restart, on: "Studio", .mac).question?.text.contains("will probably have to sign in at that computer before Glide works there again") == true }
    check(!needsSomebody(p), "power: a restart brings Glide back")
    let hide = p.choseHiding(on: "Studio")
    check(hide.question == nil && sends(p.confirmed(hide.chosen), "d301"), "privacy: starts at once where nothing can go wrong")
    check(p.privacy(on: true, reason: 0, on: .mac)?.contains("black now") == true && p.menu?.hidden == true, "privacy: the viewer says that it is on")
    check(needsSomebody(p), "power: but not behind a hidden screen")
    let restart = p.chosen(.restart, on: "Studio", .mac).chosen
    p.connected()
    p.offered(full, near: true)
    check(p.confirmed(restart) == nil, "power: nothing meant for one computer reaches another")
    check(p.menu?.hidden == false && p.privacy(on: true, reason: 0, on: .mac)?.contains("black now") == true, "privacy: a new connection starts with what the host says")

    let said: [(PrivacyFeatures, String)] = [([.available, .locks, .partsShow], "Start menu"), ([.available, .endsOnUse], "Whoever uses the keyboard or mouse there gets the desktop"),
                                             ([.available, .locks, .passwordUnknown], "Glide can't tell")]
    for (f, words) in said {
        p.connected()
        p.offered(PowerCaps(privacy: f), near: true)
        let text = p.choseHiding(on: "PC").question?.text ?? ""
        check(text.contains(words) && text.hasSuffix("Sound still plays there."), "privacy: says first: \(words)")
    }
    for r in UInt8(0)...8 {
        var on = HostPower(); on.connected()
        _ = on.privacy(on: true, reason: 0, on: .windows)
        let text = on.privacy(on: false, reason: r, on: .windows)
        check(text != nil && on.menu == nil, "privacy: the end is always said (\(r))")
    }

    var open = HostPower(); open.connected()
    check(open.notLocked(on: "Studio") == nil, "privacy: no offer to lock where that isn't offered")
    open.offered(full, near: true)
    check(open.privacy(on: false, reason: PrivacyReason.notLocked, on: .mac)?.contains("is NOT locked") == true
          && open.notLocked(on: "Studio")?.question?.title == "“Studio” is NOT locked"
          && sends(open.confirmed(open.notLocked(on: "Studio")!.chosen), "d100"), "privacy: a computer that is open is said clearly, and can be locked")

    let ends: [(PowerAction, HostPower.Ended?)] = [(.lock, nil), (.sleep, .asleep), (.signOut, .signedOut), (.restart, .restarting), (.shutDown, .off)]
    for (a, e) in ends {
        var q = HostPower(); q.connected()
        check(q.answered(action: a.rawValue, status: 0, on: .mac, now: 10) != nil && q.ended(now: 100) == e && q.ended(now: 700) == nil, "power: the end after \(a.words)")
        _ = q.answered(action: a.rawValue, status: 3, on: .mac, now: 12)
        check(q.ended(now: 100) == nil, "power: taken back: \(a.words)")
    }
    check(p.answered(action: 9, status: 0, on: .mac, now: 0) == nil, "power: an unknown action says nothing")
    check(p.answered(action: 3, status: 4, on: .mac, now: 0)?.contains("Automation") == true, "power: says what permission is missing")
    check(HostPower.Ended.asleep.line("Studio", wakes: true) == "Studio is asleep. Connecting wakes it.", "power: asleep")
}

private final class FakeCurtain: PrivacyCurtain {
    var black = false, isLocked = false, lockShows = true, locks = true, problem: String?, next: PrivacyEvent?, refusal: UInt8?
    /// The windows hang.
    var sticks = false
    /// How each try to lock was asked for.
    var tries: [Int] = []
    var asked: Int { tries.count }
    func cover() -> String? { black = problem == nil; return problem }
    func uncover() { black = black && sticks }
    var isGone: Bool { !black }
    func event() -> PrivacyEvent? { defer { next = nil }; return next }
    func lock(again: Int) { tries.append(again); if locks { isLocked = true } }
}

private final class FakeWatcher: PrivacyWatcher {
    var isAlive = true, said = ""
    func beat() { said += "b" }
    func going() { said += "g" }
    func over() { said += "." }
}

/// Quitting waits on the main thread for black windows that only the main thread can close. Runs there.
private func mainWorkTests() {
    let work = MainWork(), over = DispatchSemaphore(value: 0)
    var did: [Int] = []
    Thread.detachNewThread {
        for i in 1...2 {
            let one = DispatchSemaphore(value: 0)
            work.add { did.append(Thread.isMainThread ? i : 0); one.signal() }
            _ = work.wait(for: one, limit: 5)
        }
        work.add { did.append(3) }
        over.signal()
    }
    check(work.wait(for: over, limit: 5) && did == [1, 2, 3], "main thread: does its work while it waits, in order \(did)")
    let t = ProcessInfo.processInfo.systemUptime
    check(!work.wait(for: over, limit: 0.05) && ProcessInfo.processInfo.systemUptime - t < 2, "main thread: waits no longer than allowed")
}

private func privacyMachineTests() {
    let a = Data([1]), b = Data([2])
    /// A machine with a session of `a`, and what that was told.
    final class Rig {
        let c = FakeCurtain()
        var m: PrivacyMachine!
        var told: [String] = [], guards: [FakeWatcher] = [], guarding = true, dead = 0
        init() {
            m = PrivacyMachine(curtain: c, startGuard: { [unowned self] in
                guard guarding else { return nil }
                guards.append(FakeWatcher())
                return guards.last
            }, die: { [unowned self] in dead += 1 }, log: { _ in })
            m.began(viewer: Data([1]), session: 1, now: 0) { [unowned self] on, r in told.append("\(on ? 1 : 0)\(r)") }
        }
        func on() { m.turnOn(viewer: Data([1]), now: 0); told = [] }
        /// Ten times a second, `to` included.
        func ticks(_ from: Double, _ to: Double) { for i in 0...Int(((to - from) * 10).rounded()) { m.tick(now: from + Double(i) / 10) } }
        var over: Bool { guards.allSatisfy { $0.said.hasSuffix("g.") } }
    }
    var r = Rig()
    r.m.turnOn(viewer: a, now: 0)
    check(r.c.black && r.told == ["10"] && r.guards.count == 1, "privacy screen: on, with a second process watching")
    r.m.turnOff(now: 0)
    check(!r.c.black && r.told == ["10", "00"] && r.c.asked == 0 && r.over && r.m.isOff, "privacy screen: the viewer's own stop doesn't lock")

    r = Rig(); r.m.turnOff(now: 0); r.m.turnOn(viewer: a, now: 0); r.m.turnOn(viewer: a, now: 0)
    check(r.told == ["10"], "privacy screen: says nothing twice")

    for locks in [true, false] {
        r = Rig(); r.on(); r.c.next = .takenBack; r.c.locks = locks
        r.m.tick(now: 1); r.m.tick(now: 6)
        r.c.isLocked = false; r.told = []  // somebody signs in
        r.m.turnOn(viewer: a, now: 6)
        var other: [String] = []
        r.m.began(viewer: b, session: 2, now: 7) { on, x in other.append("\(on ? 1 : 0)\(x)") }
        r.m.turnOn(viewer: b, now: 600)
        check(r.told == ["08"] && other == ["08"] && !r.c.black, "privacy screen: whoever took it back is left alone (locks: \(locks))")
        r.m.turnOn(viewer: b, now: 601)
        check(r.c.black && other == ["08", "10"], "privacy screen: for ten minutes")
    }

    let ends: [(String, UInt8, (Rig) -> Void)] = [
        ("taken back", PrivacyReason.endedLocally, { $0.c.next = .takenBack }), ("quitting", PrivacyReason.locked, { $0.m.finish(now: 1) }),
        ("the settings", PrivacyReason.notAllowed, { $0.m.forbid(now: 1) }), ("locked by the viewer", PrivacyReason.locked, { $0.c.isLocked = true }),
    ]
    let ways: [(String, UInt8, (Rig) -> Void)] = [
        ("locked in the same moment", PrivacyReason.endedLocally, { $0.c.isLocked = true }),
        ("the viewer asks for the desktop", PrivacyReason.endedLocally, { $0.m.turnOff(now: 1) }),
        ("quitting", PrivacyReason.locked, { $0.m.finish(now: 1) }), ("the settings", PrivacyReason.notAllowed, { $0.m.forbid(now: 1) }),
        ("another viewer", PrivacyReason.locked, { _ = $0.m.claim(viewer: Data([2]), able: true, now: 1) }),
    ]
    for (what, reason, end) in ways {
        r = Rig(); r.on(); r.c.next = .takenBack
        end(r)
        r.ticks(1, 1.7)
        check(r.m.isOff && r.c.isLocked, "privacy screen: taken back, and at the same time: \(what)")
        r.c.isLocked = false; r.m.turnOn(viewer: a, now: 2)
        check(r.told == ["0\(reason)", "08"], "privacy screen: left alone all the same: \(what)")
    }
    r = Rig(); r.on(); r.c.locks = false; r.m.finish(now: 1); r.m.tick(now: 1.1)
    r.c.next = .takenBack; r.m.tick(now: 2); r.m.tick(now: 6); r.m.turnOn(viewer: a, now: 7)
    check(r.told == ["04", "08"], "privacy screen: also when it was taken back while it locked")

    r = Rig()
    var notes: [String] = [], second: [String] = []
    r.m.began(viewer: a, session: 1, now: 0, note: { on, x in notes.append("\(on ? 1 : 0)\(x)") }) { _, _ in }
    r.m.turnOn(viewer: a, now: 0); r.m.turnOn(viewer: a, now: 0); r.m.ended(session: 1, now: 1)
    r.m.began(viewer: a, session: 2, now: 2, note: { on, x in second.append("\(on ? 1 : 0)\(x)") }) { _, _ in }
    r.m.ended(session: 2, now: 3); r.ticks(13, 13.7)
    check(r.m.isOff && notes == ["10", "05"] && second == notes, "privacy screen: an organization hears why it ended, also without the viewer")

    r = Rig(); r.on(); r.c.next = .takenBack; r.c.locks = false
    r.m.tick(now: 1)
    check(r.c.black && r.c.asked == 1 && r.told.isEmpty, "privacy screen: taking it back locks first")
    r.c.isLocked = true; r.ticks(1.5, 2.1)
    check(!r.c.black && r.told == ["01"] && r.over, "privacy screen: and shows the screen when it is locked")

    r = Rig(); r.on(); r.c.next = .takenBack; r.c.locks = false
    r.m.tick(now: 1); r.m.tick(now: 5.9)
    check(r.c.black, "privacy screen: waits for the lock")
    r.m.tick(now: 6)
    check(!r.c.black && r.told == ["04"], "privacy screen: the way out works without a lock")

    r = Rig(); r.on(); r.c.next = .broken("a display is new")
    r.ticks(1, 1.7)
    check(!r.c.black && r.told == ["02"] && r.c.asked == 1, "privacy screen: broken: locked")

    r = Rig(); r.on(); r.c.isLocked = true; r.ticks(1, 1.7)
    check(!r.c.black && r.told == ["05"] && r.c.asked == 1, "privacy screen: a locked Mac needs none, and is locked by Glide as well")
    r.told = []; r.m.turnOn(viewer: a, now: 1)
    check(!r.c.black && r.told == ["05"], "privacy screen: nor does it start on one")

    r = Rig(); r.c.problem = "no"; r.m.turnOn(viewer: a, now: 0)
    check(r.told == ["02"] && r.over && r.m.isOff, "privacy screen: not possible")

    r = Rig(); r.on(); r.m.ended(session: 1, now: 1); r.m.tick(now: 10.9)
    check(r.c.black, "privacy screen: stays for a short interruption")
    var again: [String] = []
    check(r.m.claim(viewer: a, able: true, now: 10.9), "privacy screen: its viewer may come back")
    r.m.began(viewer: a, session: 2, now: 10.9) { on, x in again.append("\(on ? 1 : 0)\(x)") }
    r.m.ended(session: 1, now: 11); r.m.tick(now: 60)
    check(r.c.black && again == ["10"] && r.c.asked == 0, "privacy screen: and the late end of the old session changes nothing")

    r = Rig(); r.on(); r.m.ended(session: 1, now: 1); r.ticks(11, 11.7)
    check(!r.c.black && r.c.asked == 1 && r.m.isOff, "privacy screen: locked when the viewer is gone")

    for (viewer, able, what) in [(b, true, "another viewer"), (a, false, "the same viewer without the feature")] {
        r = Rig(); r.on()
        check(!r.m.claim(viewer: viewer, able: able, now: 1) && r.c.asked == 1 && r.c.black, "privacy screen: \(what) waits")
        r.ticks(1.1, 1.7)
        check(r.m.claim(viewer: viewer, able: able, now: 1.8) && !r.c.black && r.c.isLocked, "privacy screen: \(what) finds a locked Mac")
    }
    r = Rig(); r.on(); r.m.began(viewer: b, session: 2, now: 1) { _, _ in }
    check(r.c.asked == 1, "privacy screen: a session of another viewer locks it")
    r = Rig(); r.on(); r.m.forbid(now: 1); r.ticks(1.1, 1.7)
    check(r.told == ["03"] && r.c.isLocked && !r.c.black, "privacy screen: turned off in Settings")
    r = Rig(); r.m.forbid(now: 1); r.m.finish(now: 1)
    check(r.c.asked == 0 && r.told.isEmpty && r.m.isOff, "privacy screen: nothing to end while it is off")
    r = Rig(); r.on(); r.m.finish(now: 1); r.ticks(1.1, 1.7)
    check(r.c.isLocked && !r.c.black && r.over, "privacy screen: quitting locks")

    // Locked, but the lock screen isn't there yet: the desktop would be in plain sight.
    for (what, reason, end) in ends {
        r = Rig(); r.on(); r.c.lockShows = false; end(r)
        r.ticks(1, 1.9)
        check(r.c.isLocked && r.c.black && r.told.isEmpty && !r.m.isOver, "privacy screen: black until the lock screen shows: \(what)")
        r.c.lockShows = true; r.ticks(2, 2.4)
        check(r.c.black, "privacy screen: and until it is drawn: \(what)")
        r.ticks(2.5, 2.6)
        check(!r.c.black && r.told == ["0\(reason)"] && r.over && r.m.isOff, "privacy screen: then it goes: \(what)")

        r = Rig(); r.on(); r.c.lockShows = false; end(r)
        r.ticks(1, 2.9)
        check(r.c.black, "privacy screen: waits for a lock screen that never shows: \(what)")
        r.ticks(3, 3.2)
        check(!r.c.black && r.told == ["0\(reason)"], "privacy screen: but not for long: \(what)")

        r = Rig(); r.on(); r.c.lockShows = false; end(r)
        r.ticks(1, 1.3); r.c.isLocked = false; r.m.tick(now: 1.4)
        check(!r.c.black && r.told == ["04"] && r.c.asked <= 1, "privacy screen: whoever signs in meanwhile finds no black, and the viewer hears that it is open: \(what)")
    }
    r = Rig(); r.on(); r.c.lockShows = false; r.c.locks = false; r.m.finish(now: 1)
    r.ticks(1, 4.9); r.c.isLocked = true; r.ticks(5, 5.9)
    check(r.c.black, "privacy screen: a late lock: waits for its screen")
    r.m.tick(now: 6)
    check(!r.c.black && r.told == ["05"], "privacy screen: the way out takes no longer because of that, and it says that the Mac is locked")

    // A screen saver that a click ends covers the displays, but it isn't a lock.
    for (what, reason, end) in ends where what != "locked by the viewer" {
        r = Rig(); r.on(); r.ticks(1, 1.9)
        check(r.c.black && r.told.isEmpty && r.c.asked == 0, "privacy screen: a screen saver changes nothing")
        end(r); r.ticks(2, 2.4)
        check(r.c.black && r.c.isLocked && r.c.tries == [0], "privacy screen: beneath a screen saver it locks first: \(what)")
        r.ticks(2.5, 2.6)
        check(!r.c.black && r.told == ["0\(reason)"] && r.over, "privacy screen: and then goes: \(what)")

        r = Rig(); r.on(); r.c.locks = false; end(r); r.ticks(1, 5.9)
        check(r.c.black && r.c.tries == [0, 1, 2, 3], "privacy screen: a screen saver that stays one is no lock: \(what)")
        r.ticks(6, 7)
        check(!r.c.black && r.told == ["04"], "privacy screen: but the way out takes no longer: \(what)")
    }
    r = Rig(); r.on(); r.m.ended(session: 1, now: 1); r.ticks(1, 10.9)
    check(r.c.black && r.c.asked == 0, "privacy screen: the viewer is gone while a screen saver runs")
    r.ticks(11, 11.7)
    check(!r.c.black && r.c.isLocked && r.c.asked == 1, "privacy screen: that locks, too")
    r = Rig(); r.on(); r.ticks(1, 5); r.c.isLocked = true; r.ticks(5.1, 5.5)
    check(r.c.black && r.c.asked == 1, "privacy screen: the password is due while a screen saver runs")
    r.ticks(5.6, 5.7)
    check(!r.c.black && r.told == ["05"], "privacy screen: then the lock takes over")
    // The clock is set back while it locks: the lock doesn't look like one any more.
    r = Rig(); r.on(); r.c.lockShows = false; r.m.finish(now: 1); r.ticks(1, 1.3); r.c.locks = false; r.c.isLocked = false; r.ticks(1.4, 6)
    check(!r.c.black && r.m.isOff, "privacy screen: a clock that is set back doesn't hold the black up")
    privacyGuardTests()
    mainWorkTests()

    r = Rig(); r.guarding = false; r.m.turnOn(viewer: a, now: 0)
    check(!r.c.black && r.told == ["06"] && r.m.isOff, "privacy screen: nothing is hidden without the second process")
    r = Rig(); r.c.refusal = PrivacyReason.noPassword; r.m.turnOn(viewer: a, now: 0)
    check(!r.c.black && r.told == ["07"] && r.guards.isEmpty, "privacy screen: nor if locking asks for no password")

    r = Rig(); r.on()
    for i in 0..<31 { r.m.tick(now: Double(i) / 10) }
    check(r.guards[0].said == "bbbb", "privacy screen: the second process hears once a second that all is well")
    r.guards[0].isAlive = false; r.m.tick(now: 11)
    check(r.guards.count == 2 && r.c.black && r.told.isEmpty, "privacy screen: a second process that ends is started again")
    r.guards[1].isAlive = false; r.m.tick(now: 12)
    check(r.guards.count == 2 && r.c.black && r.c.asked == 1, "privacy screen: if it ends again at once, the Mac is locked")
    r.ticks(12.1, 12.7)
    check(!r.c.black && r.told == ["06"], "privacy screen: and the viewer hears why")
    r = Rig(); r.on(); r.guards[0].isAlive = false; r.guarding = false; r.m.tick(now: 60)
    check(r.c.asked == 1, "privacy screen: so it is if it can't be started again")

    r = Rig(); r.on(); r.c.next = .takenBack; r.c.locks = false
    for i in 0..<50 { r.m.tick(now: 1 + Double(i) / 10) }
    check(r.c.tries == [0, 1, 2, 3] && r.c.black, "privacy screen: a lock that doesn't come is tried again")

    r = Rig(); r.on(); r.c.sticks = true; r.c.next = .takenBack
    r.ticks(1, 1.7)
    check(r.m.isOver && !r.m.isOff && r.told.isEmpty && r.guards[0].said == "bg", "privacy screen: not over before the black is really gone")
    r.m.tick(now: 13.4)
    check(r.dead == 0, "privacy screen: the second process has its time first")
    r.m.tick(now: 13.7)
    check(r.dead == 1, "privacy screen: black that doesn't go away ends Glide")
    r.c.black = false; r.m.tick(now: 13.8)
    check(r.m.isOff && r.told == ["01"] && r.over, "privacy screen: over when it is gone")
}

private func privacyGuardTests() {
    /// What the second process makes of `said`; then the pipe is closed, or nothing comes any more.
    func end(_ said: String, open: Bool = false) -> PrivacyGuard.End {
        let pipe = Pipe()
        try? pipe.fileHandleForWriting.write(contentsOf: Data(said.utf8))
        if !open { try? pipe.fileHandleForWriting.close() }
        defer { try? pipe.fileHandleForWriting.close() }
        return PrivacyGuard.listen(first: 0.15, hung: 0.1, gone: 0.05) { (try? pipe.fileHandleForReading.read(upToCount: 1))?.first }
    }
    check(end("bbg.") == .over, "privacy guard: told that it is over")
    check(end("") == .died && end("bg") == .died && end("x", open: true) == .died, "privacy guard: notices the end of the host")
    check(end("", open: true) == .hangs, "privacy guard: notices a host that hangs before the screens are black")
    check(end("bb", open: true) == .hangs && end("bg", open: true) == .hangs, "privacy guard: notices a host that hangs")

    // It locks before it ends a host that hangs, and that takes the black away.
    func locks(after: TimeInterval, shows: TimeInterval?, black: Bool = true) -> TimeInterval {
        let t = ProcessInfo.processInfo.systemUptime
        let since = { ProcessInfo.processInfo.systemUptime - t }
        PrivacyGuard.lock(isLocked: { since() >= after }, shows: black ? { shows.map { since() >= $0 } ?? false } : nil) { _ in }
        return since()
    }
    let drawn = locks(after: 0.1, shows: 0.3), never = locks(after: 0.1, shows: nil), gone = locks(after: 0.1, shows: nil, black: false)
    check(drawn >= 0.8 && drawn < 1.8, "privacy guard: waits until the lock screen is drawn (\(drawn))")
    check(never >= 2.1 && never < 4, "privacy guard: but not for long if it never shows (\(never))")
    check(gone < 0.6, "privacy guard: waits for nothing if the black is gone (\(gone))")

    let words: [(String, PasswordAfterLock?)] = [
        ("2026-12-24 12:00:00.000 sysadminctl[1:2] screenLock delay is immediate\n", .atOnce), ("screenLock is off", .never),
        ("screenLock delay is 300 seconds", .after(seconds: 300)), ("screenLock delay is 0 seconds", .atOnce),
        ("screenLock delay is", nil), ("sysadminctl: not known", nil), ("", nil),
    ]
    for (said, means) in words { check(PasswordAfterLock.parse(said) == means, "password after locking: “\(said.trimmingCharacters(in: .newlines))”") }
}

private func localInputTests() {
    var f = LocalInputFilter(doubleClick: 0.5, glide: 77)
    check(f.see(.keyDown(code: 53), sender: 77, at: 0) == .pass && f.see(.buttonDown(0), sender: 77, at: 0) == .pass && f.see(.buttonDown(0), sender: 77, at: 0.1) == .pass,
          "local input: the viewer's never counts")
    check(f.see(.keyDown(code: 0), sender: 88, at: 0) == .pass && f.see(.keyDown(code: 53), sender: 88, at: 0) == .takenBack
          && f.see(.buttonDown(0), sender: 88, at: 0.1) == .pass && f.see(.buttonDown(0), sender: 88, at: 0.2) == .takenBack,
          "local input: a key that another program passes on is a way out as well")
    f = LocalInputFilter(doubleClick: 0.5, glide: 77)
    check(f.see(.keyDown(code: 0), sender: 0, at: 1) == .drop && f.see(.other, sender: 0, at: 1) == .drop, "local input: ignored")
    check(f.see(.keyDown(code: 53), sender: 0, at: 1) == .takenBack, "local input: Esc takes it back")
    check(f.see(.buttonDown(0), sender: 0, at: 2) == .drop && f.see(.buttonDown(0), sender: 0, at: 3) == .drop && f.see(.buttonDown(0), sender: 0, at: 3.4) == .takenBack, "local input: so does a double-click")
    let shift: UInt64 = 0x2_0000, command: UInt64 = 0x10_0000
    f = LocalInputFilter(doubleClick: 0.5, glide: 77, held: shift | 0x100)
    check(f.see(.keyUp(code: 7), sender: 0, at: 0) == .pass && f.see(.buttonUp(1), sender: 0, at: 0) == .pass, "local input: what was held before comes up")
    check(f.see(.keyDown(code: 7), sender: 0, at: 1) == .drop && f.see(.keyUp(code: 7), sender: 0, at: 1) == .drop
          && f.see(.buttonDown(1), sender: 0, at: 1) == .drop && f.see(.buttonUp(1), sender: 0, at: 1) == .drop, "local input: a dropped press has no release")
    check(f.see(.modifiers(shift | command), sender: 0, at: 2) == .drop && f.see(.modifiers(shift), sender: 0, at: 2) == .drop
          && f.see(.modifiers(0), sender: 0, at: 2) == .pass && f.see(.modifiers(shift), sender: 0, at: 2) == .drop, "local input: modifiers only come up")
}
