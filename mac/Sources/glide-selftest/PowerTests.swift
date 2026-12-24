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
    let mac = Data(repeating: 1, count: 32), other = Data(repeating: 2, count: 32)
    let full = PowerCaps(actions: 0b11111, flags: PowerCaps.unlocks, privacy: [.available, .ignoresLocal, .locks], cards: [card])
    var p = HostPower()
    p.connected(host: mac)
    check(p.menu == nil, "power menu: nothing before the host offers it")
    check(p.offered(full) == nil && p.menu?.actions.map(\.action) == PowerAction.allCases && p.menu?.actions.map(\.asks) == [false, false, true, true, true] && p.menu?.hidden == false,
          "power menu: what the host offers, and what asks first")
    check(p.chosen(.sleep, on: "Studio").question == nil && p.chosen(.restart, on: "Studio").question?.title == "Restart “Studio”?", "power: questions")
    var locked = HostPower(); locked.connected(host: mac)
    _ = locked.offered(PowerCaps(actions: 1))
    check(locked.chosen(.lock, on: "PC").question?.text.contains("can't unlock it from here") == true && locked.menu?.hidden == nil, "power: lock asks when it can't be unlocked from here")

    func sends(_ m: ClientMessage?, _ hex: String) -> Bool { m?.encoded.hex == hex }
    let hide = p.choseHiding(on: "Studio")
    check(hide.question == nil && sends(p.confirmed(hide.chosen), "d301"), "privacy: starts at once where nothing can go wrong")
    check(p.privacy(on: true, reason: 0, on: .mac)?.contains("black now") == true && p.menu?.hidden == true, "privacy: the viewer says that it is on")
    p.connected(host: mac)
    check(sends(p.offered(full), "d301") && p.offered(full) == nil, "privacy: asked for again after an interruption, once")
    let restart = p.chosen(.restart, on: "Studio").chosen
    p.connected(host: other)
    check(p.offered(full) == nil && p.confirmed(restart) == nil, "power: nothing meant for one computer reaches another")
    p.connected(host: mac)
    check(p.offered(full) == nil, "privacy: what was meant for the first computer is forgotten")

    let said: [(PrivacyFeatures, String)] = [([.available, .locks, .partsShow], "Start menu"), ([.available, .endsOnUse], "Whoever uses the keyboard or mouse there gets the desktop"),
                                             ([.available, .locks, .passwordUnknown], "Glide can't tell")]
    for (f, words) in said {
        _ = p.offered(PowerCaps(privacy: f))
        check(p.choseHiding(on: "PC").question?.text.contains(words) == true, "privacy: says first: \(words)")
    }
    for r in UInt8(0)...6 {
        var on = HostPower(); on.connected(host: mac)
        _ = on.privacy(on: true, reason: 0, on: .windows)
        let text = on.privacy(on: false, reason: r, on: .windows)
        check(text != nil && on.menu == nil, "privacy: the end is always said (\(r))")
        on.connected(host: mac)
        check(on.offered(full) == nil, "privacy: not started again after it ended (\(r))")
    }

    let ends: [(PowerAction, HostPower.Ended?)] = [(.lock, nil), (.sleep, .asleep), (.signOut, .signedOut), (.restart, .restarting), (.shutDown, .off)]
    for (a, e) in ends {
        var q = HostPower(); q.connected(host: mac)
        check(q.answered(action: a.rawValue, status: 0, on: .mac, now: 10) != nil && q.ended(now: 100) == e && q.ended(now: 700) == nil, "power: the end after \(a.words)")
        _ = q.answered(action: a.rawValue, status: 3, on: .mac, now: 12)
        check(q.ended(now: 100) == nil, "power: taken back: \(a.words)")
    }
    check(p.answered(action: 9, status: 0, on: .mac, now: 0) == nil, "power: an unknown action says nothing")
    check(p.answered(action: 3, status: 4, on: .mac, now: 0)?.contains("Automation") == true, "power: says what permission is missing")
    check(HostPower.Ended.asleep.line("Studio", wakes: true) == "Studio is asleep. Connecting wakes it.", "power: asleep")
}

private final class FakeCurtain: PrivacyCurtain {
    var black = false, isLocked = false, locks = true, problem: String?, next: PrivacyEvent?, asked = 0
    func cover() -> String? { black = problem == nil; return problem }
    func uncover() { black = false }
    func event() -> PrivacyEvent? { defer { next = nil }; return next }
    func lock() -> String? { asked += 1; if locks { isLocked = true }; return locks ? nil : "no" }
}

private func privacyMachineTests() {
    let a = Data([1]), b = Data([2])
    /// A machine with a session of `a`, and what that was told.
    final class Rig {
        let c = FakeCurtain()
        var m: PrivacyMachine!
        var told: [String] = [], guards = 0
        init() {
            m = PrivacyMachine(curtain: c, startGuard: { [unowned self] in guards += 1; return { self.guards -= 1 } }, log: { _ in })
            m.began(viewer: Data([1]), session: 1, now: 0) { [unowned self] on, r in told.append("\(on ? 1 : 0)\(r)") }
        }
        func on() { m.turnOn(viewer: Data([1])); told = [] }
    }
    var r = Rig()
    r.m.turnOn(viewer: a)
    check(r.c.black && r.told == ["10"] && r.guards == 1, "privacy screen: on, with a second process watching")
    r.m.turnOff()
    check(!r.c.black && r.told == ["10", "00"] && r.c.asked == 0 && r.guards == 0 && r.m.isOff, "privacy screen: the viewer's own stop doesn't lock")

    r = Rig(); r.on(); r.c.next = .takenBack; r.c.locks = false
    r.m.tick(now: 1)
    check(r.c.black && r.c.asked == 1 && r.told.isEmpty, "privacy screen: taking it back locks first")
    r.c.isLocked = true; r.m.tick(now: 1.5)
    check(!r.c.black && r.told == ["01"] && r.guards == 0, "privacy screen: and shows the screen when it is locked")

    r = Rig(); r.on(); r.c.next = .takenBack; r.c.locks = false
    r.m.tick(now: 1); r.m.tick(now: 5.9)
    check(r.c.black, "privacy screen: waits for the lock")
    r.m.tick(now: 6)
    check(!r.c.black && r.told == ["04"], "privacy screen: the way out works without a lock")

    r = Rig(); r.on(); r.c.next = .broken("a display is new")
    r.m.tick(now: 1); r.m.tick(now: 1.1)
    check(!r.c.black && r.told == ["02"] && r.c.asked == 1, "privacy screen: broken: locked")

    r = Rig(); r.on(); r.c.isLocked = true; r.m.tick(now: 1)
    check(!r.c.black && r.told == ["05"] && r.c.asked == 0, "privacy screen: a locked Mac needs none")
    r.told = []; r.m.turnOn(viewer: a)
    check(!r.c.black && r.told == ["05"], "privacy screen: nor does it start on one")

    r = Rig(); r.c.problem = "no"; r.m.turnOn(viewer: a)
    check(r.told == ["02"] && r.guards == 0 && r.m.isOff, "privacy screen: not possible")

    r = Rig(); r.on(); r.m.ended(session: 1, now: 1); r.m.tick(now: 10.9)
    check(r.c.black, "privacy screen: stays for a short interruption")
    var again: [String] = []
    check(r.m.claim(viewer: a, able: true, now: 10.9), "privacy screen: its viewer may come back")
    r.m.began(viewer: a, session: 2, now: 10.9) { on, x in again.append("\(on ? 1 : 0)\(x)") }
    r.m.ended(session: 1, now: 11); r.m.tick(now: 60)
    check(r.c.black && again == ["10"] && r.c.asked == 0, "privacy screen: and the late end of the old session changes nothing")

    r = Rig(); r.on(); r.m.ended(session: 1, now: 1); r.m.tick(now: 11); r.m.tick(now: 11.1)
    check(!r.c.black && r.c.asked == 1 && r.m.isOff, "privacy screen: locked when the viewer is gone")

    for (viewer, able, what) in [(b, true, "another viewer"), (a, false, "the same viewer without the feature")] {
        r = Rig(); r.on()
        check(!r.m.claim(viewer: viewer, able: able, now: 1) && r.c.asked == 1 && r.c.black, "privacy screen: \(what) waits")
        r.m.tick(now: 1.1)
        check(r.m.claim(viewer: viewer, able: able, now: 1.2) && !r.c.black && r.c.isLocked, "privacy screen: \(what) finds a locked Mac")
    }
    r = Rig(); r.on(); r.m.began(viewer: b, session: 2, now: 1) { _, _ in }
    check(r.c.asked == 1, "privacy screen: a session of another viewer locks it")
    r = Rig(); r.on(); r.m.forbid(now: 1); r.m.tick(now: 1.1)
    check(r.told == ["03"] && r.c.isLocked && !r.c.black, "privacy screen: turned off in Settings")
    r = Rig(); r.m.forbid(now: 1); r.m.finish(now: 1)
    check(r.c.asked == 0 && r.told.isEmpty && r.m.isOff, "privacy screen: nothing to end while it is off")
    r = Rig(); r.on(); r.m.finish(now: 1); r.m.tick(now: 1.1)
    check(r.c.isLocked && !r.c.black && r.guards == 0, "privacy screen: quitting locks")
}

private func localInputTests() {
    var f = LocalInputFilter(doubleClick: 0.5)
    check(f.see(.keyDown(code: 53), sender: 77, at: 0) == .pass && f.see(.buttonDown(0), sender: 77, at: 0) == .pass && f.see(.buttonDown(0), sender: 77, at: 0.1) == .pass,
          "local input: the viewer's never counts")
    check(f.see(.keyDown(code: 0), sender: 0, at: 1) == .drop && f.see(.other, sender: 0, at: 1) == .drop, "local input: ignored")
    check(f.see(.keyDown(code: 53), sender: 0, at: 1) == .takenBack, "local input: Esc takes it back")
    check(f.see(.buttonDown(0), sender: 0, at: 2) == .drop && f.see(.buttonDown(0), sender: 0, at: 3) == .drop && f.see(.buttonDown(0), sender: 0, at: 3.4) == .takenBack, "local input: so does a double-click")
    let shift: UInt64 = 0x2_0000, command: UInt64 = 0x10_0000
    f = LocalInputFilter(doubleClick: 0.5, held: shift | 0x100)
    check(f.see(.keyUp(code: 7), sender: 0, at: 0) == .pass && f.see(.buttonUp(1), sender: 0, at: 0) == .pass, "local input: what was held before comes up")
    check(f.see(.keyDown(code: 7), sender: 0, at: 1) == .drop && f.see(.keyUp(code: 7), sender: 0, at: 1) == .drop
          && f.see(.buttonDown(1), sender: 0, at: 1) == .drop && f.see(.buttonUp(1), sender: 0, at: 1) == .drop, "local input: a dropped press has no release")
    check(f.see(.modifiers(shift | command), sender: 0, at: 2) == .drop && f.see(.modifiers(shift), sender: 0, at: 2) == .drop
          && f.see(.modifiers(0), sender: 0, at: 2) == .pass && f.see(.modifiers(shift), sender: 0, at: 2) == .drop, "local input: modifiers only come up")
    let pipe = Pipe()
    PrivacyGuard.release(pipe.fileHandleForWriting)
    check(PrivacyGuard.wait(pipe.fileHandleForReading), "privacy guard: told that it is over")
    let dead = Pipe()
    try? dead.fileHandleForWriting.close()
    check(!PrivacyGuard.wait(dead.fileHandleForReading), "privacy guard: notices the end of the host")
}
