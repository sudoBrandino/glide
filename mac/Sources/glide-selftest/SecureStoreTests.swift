import Foundation
import GlideCore

// The stored brokers and the wording of secure screens (docs/PROTOCOL.md §10).

private func key(_ b: UInt8) -> Data { Data(repeating: b, count: 32) }

func secureStoreTests() {
    let (broker, pc, home, tail, date) = (key(1), key(2), "192.168.1.5:7421", "100.64.0.5:7421", Date(timeIntervalSince1970: 1_800_000_000))
    var s = SecureScreensStore()
    check(s.broker(pcKey: pc, address: home) == nil && !s.forget(pcKey: pc, address: home), "secure store: starts empty")
    s.setUp(broker, pcKey: pc, address: home, name: "desk", at: date)
    check(s.broker(pcKey: pc, address: home) == broker && s.broker(pcKey: pc, address: tail) == broker, "secure store: found by the PC's key at any address")
    check(s.broker(pcKey: key(9), address: tail) == nil, "secure store: not for another PC")

    // A program on the PC changes Glide's ordinary key, and the person pairs again.
    check(s.broker(pcKey: key(3), address: home) == broker, "secure store: a new ordinary key doesn't lose the broker")
    var t = s
    check(t.seen(broker, pcKey: key(3), address: home) && t.broker(pcKey: key(3), address: tail) == broker && t.pcs.count == 1, "secure store: the new key is learned once the broker has answered")
    check(!t.seen(broker, pcKey: key(3), address: home) && !t.seen(key(8), pcKey: pc, address: tail), "secure store: nothing to learn")

    // Another PC gets the address.
    t = s
    t.forget(pcKey: key(4), address: home)
    check(t.broker(pcKey: key(4), address: home) == nil && t.broker(pcKey: pc, address: tail) == broker, "secure store: Forget for a PC with a borrowed address keeps the first one")
    t.setUp(key(5), pcKey: key(4), address: home, name: "desk", at: date)
    check(t.broker(pcKey: key(4), address: home) == key(5) && t.broker(pcKey: pc, address: home) == broker && t.pcs.count == 2, "secure store: the key counts before the address")
    t.forget(pcKey: pc, address: tail)
    check(t.broker(pcKey: pc, address: tail) == nil && t.pcs.count == 1, "secure store: Forget")
    t.setUp(key(5), pcKey: key(4), address: tail, name: "desk", at: date)
    check(t.pcs.count == 1 && t.pcs[0].addresses == [home, tail], "secure store: set up again with the same broker")

    // The name in the lock frame is the one from the set-up.
    var named = s
    let long = "Office\u{202E}\n🔒 of the whole family on the second floor"
    named.setUp(key(6), pcKey: key(7), address: "10.0.0.9:7421", name: long, at: date)
    check(named.name(broker: key(6)) == "Office of the whole family on…" && named.name(broker: broker) == "desk" && named.name(broker: key(8)) == nil, "secure store: the name from the set-up, short and without what changes the text around it")
    named.seen(key(6), pcKey: key(3), address: home)
    check(named.name(broker: key(6)) == "Office of the whole family on…", "secure store: nothing changes it later")
    let old = try! JSONDecoder().decode(SecureScreensStore.self, from: Data(#"{"pcs":[{"broker":"\#(broker.hex)","pcKeys":[],"addresses":["a"],"since":""}]}"#.utf8))
    check(old.broker(pcKey: pc, address: "a") == broker && old.name(broker: broker) == nil, "secure store: one without a name")

    // The two words in the lock frame.
    let words = t.words(broker: key(5))
    check(words?.split(separator: " ").count == 2 && s.words(broker: broker) != nil && old.words(broker: broker) == nil && s.words(broker: key(8)) == nil, "secure store: two words of its own for each PC")
    t.setUp(key(5), pcKey: key(4), address: home, name: "desk", at: date)
    check(t.words(broker: key(5)) == words, "secure store: the same words when it is set up again")
    let many = (0 ..< 300).map { _ in SecureWords.pick() }
    check(Set(SecureWords.all).count == 256 && Set(many).count > 280 && many.allSatisfy { Set($0.split(separator: " ")).count == 2 }, "secure store: any two of 256 words")
    let later = (0 ..< 5).map { _ in
        t.forget(pcKey: key(4), address: home)
        t.setUp(key(5), pcKey: key(4), address: home, name: "desk", at: date)
        return t.words(broker: key(5))
    }
    check(!later.contains(nil) && Set(later + [words]).count > 1, "secure store: new words after Forget")

    // Failed attempts belong to the PC's ordinary key and stay after Forget.
    var l = SecurePairingLimit()
    for _ in 0 ..< 3 { l.attempt(date) }
    s.setLimit(l, pcKey: pc)
    s.forget(pcKey: pc, address: home)
    check(s.pcs.isEmpty && s.limit(pcKey: pc).blocked(date) != nil && s.limit(pcKey: key(3)) == SecurePairingLimit(), "secure store: Forget gives no new attempts")

    t.setLimit(l, pcKey: pc)
    let json = try! JSONEncoder().encode(t)
    let back = try? JSONDecoder().decode(SecureScreensStore.self, from: json)
    check(back == t && back?.limit(pcKey: pc).blocked(date) != nil, "secure store: saved and read")
    check((try? JSONDecoder().decode(SecureScreensStore.self, from: Data("{}".utf8))) == SecureScreensStore(), "secure store: an empty file")
    let bad = String(decoding: json, as: UTF8.self).replacingOccurrences(of: key(5).hex, with: "05")
    check((try? JSONDecoder().decode(SecureScreensStore.self, from: Data(bad.utf8))) == nil, "secure store: a damaged key is an error, not an unknown PC")
    t.setLimit(SecurePairingLimit(), pcKey: pc)
    check(!String(decoding: try! JSONEncoder().encode(t), as: UTF8.self).contains(pc.hex), "secure store: after a success nothing is left")
}

func secureTextTests() {
    typealias T = SecureScreensText
    let missing: [SecureScreens.Missing] = [.reconnecting, .notOffered, .versions, .otherKey, .unknownHere, .refused(3)]
    for m in missing {
        let (a, b) = (T.card(.missing(m, button: false), pc: "desk"), T.card(.missing(m, button: true), pc: "desk"))
        check(a != nil && !a!.canContinue && !a!.detail.isEmpty && !a!.detail.contains(T.warning), "secure text: \(m)")
        check(b?.canContinue == true && b!.detail.hasSuffix(T.warning), "secure text: \(m), the warning is with the button")
        let forget = m == .notOffered || m == .otherKey
        check(b!.detail.contains("choose Forget") == forget, "secure text: \(m) \(forget ? "names" : "doesn't name") the way out")
    }
    for s in [SecureScreens.Shows.normal(continued: false), .normal(continued: true), .desktop, .shortGap, .screen(SecureScreen(prompt: 7, kind: .lock, access: .control))] {
        check(T.card(s, pc: "desk") == nil, "secure text: nothing for \(s)")
    }
    for k in [SecureScreen.Kind.prompt, .lock, .other, .otherSession] {
        for w in [SecureScreen.Why.none, .notAllowed, .policy, .otherWindow, .accessibilityMenu, .clock, .clockNeedsPC] {
            let c = T.card(.screen(SecureScreen(prompt: 0, kind: k, access: .none, why: w)), pc: "desk")
            check(c != nil && !c!.title.isEmpty && !c!.detail.isEmpty && !c!.canContinue, "secure text: \(k) without access, \(w)")
        }
    }
    let waiting = T.start(pc: "desk", again: false, status: .waiting)
    let closed = T.start(pc: "desk", again: false, status: .windowClosed)
    let open = T.start(pc: "desk", again: false, status: .windowOpen)
    let versions = T.start(pc: "desk", again: false, status: .versions)
    check(waiting.detail.contains("waiting") && waiting.detail.contains("all users (.msi)") && waiting.detail.contains("Set up…"), "secure setup: no report yet, and where to look")
    check(closed.detail.contains("This computer") && closed.detail.contains("administrator") && closed != waiting, "secure setup: open the window at the PC")
    check(open.detail.contains("Allow another computer") && open.detail.contains("On this Mac, choose Start"), "secure setup: check the window before starting")
    check(versions.detail.contains(".msi") && versions.title.contains("update") && !versions.detail.contains("Start"), "secure setup: incompatible versions")
    let (typing, comparing) = (T.pairing(.typing(973_429), pc: "desk"), T.pairing(.comparing(1_042), pc: "desk"))
    check(typing.title == "973 429" && comparing.title == "001 042" && comparing.detail.contains("Ctrl+Alt+Del") && comparing.detail.contains("Doesn't Match"), "secure text: the codes")
    check(typing.detail.contains("At the PC") && comparing.detail.contains("On this Mac") && comparing.detail.contains("own keyboard"), "secure setup: which computer for each step")
    // A program can imitate the screen, but not at once after Ctrl+Alt+Del.
    check(comparing.detail.contains("by itself") && comparing.detail.contains("Esc") && comparing.detail.contains("clock"), "secure text: how to tell an imitation")
    // The PC's "it fits" proves nothing: only the last step may say that it's done.
    for p in [SecureScreens.Pairing.connecting, .typing(1), .comparing(1), .saving] {
        let t = T.pairing(p, pc: "desk")
        check(!t.title.contains("Setup complete") && !t.detail.contains("lock frame"), "secure text: \(p) doesn't say done")
    }
    check(T.pairing(.done, pc: "desk").detail.contains("lock frame"), "secure text: the end names the lock frame")
    check(T.pairing(.done, pc: "desk", words: "maple lantern").detail.contains("“maple lantern”") && T.start(pc: "desk", again: true, status: .waiting, words: "maple lantern").detail.contains("“maple lantern”"), "secure text: the two words, at the end of the set-up and later")
    for p in [SecureScreens.Pairing.connecting, .typing(1), .comparing(1), .saving, .failed(.dropped)] {
        let t = T.pairing(p, pc: "desk", words: "maple lantern")
        check(!(t.title + t.detail).contains("maple"), "secure text: \(p) doesn't say the words")
    }
    check(T.pairing(.refused(600), pc: "desk").detail.contains("10 minutes") && T.pairing(.refused(5), pc: "desk").detail.contains("1 minute."), "secure text: the pause")
}
