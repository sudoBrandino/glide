import Foundation
import Testing

@testable import GlideCore

/// This Mac's microphone for the other computer (PROTOCOL.md §14); the same cases as
/// windows/src/viewer/microphone.rs.
@Suite @MainActor struct ViewerMicrophoneTests {
    final class Rig: @unchecked Sendable {
        final class Device: MicrophoneDevice {
            let rig: Rig
            init(_ r: Rig) { rig = r }
            func close() { rig.isOpen = false }
        }
        var isOpen = false, opened = 0
        var hear: ((UInt64, [Float]) -> Void)?, failed: ((String) -> Void)?
        var sent: [ClientMessage] = [], said: [String] = []
        /// What macOS and the device say.
        var refused: String?, broken: String?, stuck = false, locked: Bool? = false
        /// macOS was told not to slow Glide down.
        var awake = false
        /// The microphone's clock stands still, unless a test moves it.
        var now = ContinuousClock.now
        private(set) var mic: ViewerMicrophone!

        init(answer: TimeInterval = 60, every: TimeInterval = 0.01) {
            let hooks = ViewerMicrophone.Hooks(
                allowed: { [unowned self] in $0(self.refused) },
                open: { [unowned self] hear, failed in
                    if let b = self.broken { throw ViewerMicrophone.Problem(b) }
                    (self.hear, self.failed, self.isOpen) = (hear, failed, true)
                    self.opened += 1
                    return Device(self)
                },
                send: { [unowned self] in self.sent.append($0) }, canSend: { [unowned self] in !self.stuck }, locked: { [unowned self] in self.locked },
                awake: { [unowned self] in
                    #expect(self.awake != $0)
                    self.awake = $0
                },
                changed: { [unowned self] in if let t = $0 { self.said.append(t) } })
            mic = ViewerMicrophone(other: { "the PC" }, hooks: hooks, answer: answer, every: every, clock: { [unowned self] in self.now })
        }

        /// Until it is off, or three seconds.
        @MainActor func goesOff() async {
            for _ in 0..<300 where mic.isOn == true { try? await Task.sleep(nanoseconds: 10_000_000) }
            await settle()
        }
        /// What it does on its own queue has happened, and what that sent to the main thread.
        @MainActor func settle() async {
            for _ in 0..<3 {
                await withCheckedContinuation { c in mic.queue.async { DispatchQueue.main.async { c.resume() } } }
            }
        }
        @MainActor func host(_ s: SoundMessage.MicState) async {
            mic.received(.micState(s))
            await settle()
        }
        @MainActor func records() async {
            mic.received(.caps(.microphone))
            mic.toggle()
            await host(.recording)
        }
    }

    static let on = ClientMessage.sound(.micConfig(AudioConfig(codec: .opus, sampleRate: 48_000, channels: 1, frameSamples: 960)))
    static let off = ClientMessage.sound(.micConfig(.off))

    static func bytes(_ m: [ClientMessage]) -> [Data] { m.map(\.encoded) }

    /// While the PC shows a protected screen (§10.5).
    @Test func isSilentAtAProtectedScreen() async {
        let r = Rig()
        await r.records()
        #expect(r.isOpen && r.mic.sign == true)
        let hear = r.hear
        r.sent = []
        r.said = []
        r.mic.setBlocked(true)
        // At once, also for what is on its way.
        hear?(5_000_000, [Float](repeating: 0.1, count: 2400))
        await r.settle()
        #expect(!r.isOpen && r.sent.isEmpty)
        #expect(r.mic.isOn == true && r.mic.sign == false && r.awake, "it is still on, and looks at the lock")
        await r.host(.on)
        await r.host(.recording)
        #expect(!r.isOpen && r.opened == 1, "whatever the host says")
        r.mic.setBlocked(false)
        await r.settle()
        #expect(r.isOpen && r.opened == 2 && r.mic.sign == true && r.said.isEmpty)
        hear?(5_000_000, [Float](repeating: 0.1, count: 2400))
        await r.settle()
        #expect(r.sent.isEmpty, "from before it")
        r.hear?(6_000_000, [Float](repeating: 0.1, count: 2400))
        await r.settle()
        #expect(r.sent.count == 2)

        // Off works at any time, on only after it.
        r.mic.setBlocked(true)
        r.sent = []
        r.mic.toggle()
        #expect(r.mic.isOn == false && Self.bytes(r.sent) == Self.bytes([Self.off]))
        r.mic.toggle()
        #expect(r.mic.isOn == false && r.sent.count == 1 && r.said.last == "You can turn your microphone on when the desktop of the PC is back.")
        r.mic.setBlocked(false)
        await r.settle()
        #expect(r.mic.isOn == false && !r.isOpen, "nor by itself")
    }

    /// This Mac was locked meanwhile, and the look for that came too late.
    @Test func staysOffWhenThisMacIsLockedAfterAProtectedScreen() async {
        let r = Rig(every: 60)
        await r.records()
        r.mic.setBlocked(true)
        r.locked = true
        r.mic.setBlocked(false)
        await r.settle()
        #expect(r.mic.isOn == false && !r.isOpen && r.opened == 1)
    }

    @Test func listensOnlyWhileAProgramRecords() async {
        let r = Rig()
        r.mic.toggle()
        #expect(r.mic.isOn == nil && r.sent.isEmpty, "the host said nothing about it")
        r.mic.received(.caps(.opus))
        #expect(r.mic.isOn == nil)
        r.mic.received(.caps(.microphone))
        #expect(r.mic.isOn == false && r.mic.sign == nil)
        await r.host(.recording)
        #expect(r.mic.isOn == false && !r.isOpen, "a host can't turn it on")
        #expect(Self.bytes(r.sent) == Self.bytes([Self.off]) && !r.awake, "and hears that")
        await r.host(.off(why: 0))
        r.sent = []

        r.mic.toggle()
        #expect(r.mic.isOn == true && r.mic.sign == false && Self.bytes(r.sent) == Self.bytes([Self.on]))
        #expect(r.awake, "from the click on")
        await r.host(.on)
        #expect(r.mic.sign == false && !r.isOpen && r.said == ["Your microphone is on. Programs on the PC can use it now."], "nobody listens yet")
        await r.host(.recording)
        #expect(r.mic.sign == true && r.isOpen)
        r.sent = []
        r.hear?(5_000_000, [Float](repeating: 0.1, count: 2400))
        await r.settle()
        #expect(r.sent.count == 2)
        for (i, m) in r.sent.enumerated() {
            guard case let .sound(.micFrame(seq, us, data)) = m else { Issue.record("\(m)"); continue }
            #expect(seq == UInt32(i) && data.count == 120 && abs(Int(us) - 5_000_000 - i * 20_000) < 10_000)
        }
        r.sent = []
        await r.host(.on)
        #expect(!r.isOpen)
        r.hear?(6_000_000, [Float](repeating: 0.1, count: 2400))
        await r.settle()
        #expect(r.sent.isEmpty, "closed")
        await r.host(.recording)
        #expect(r.isOpen && r.opened == 2)
        r.mic.toggle()
        await r.settle()
        #expect(!r.isOpen && r.mic.isOn == false && Self.bytes(r.sent) == Self.bytes([Self.off]))
        await r.host(.recording)
        #expect(!r.isOpen && r.mic.isOn == false && r.mic.sign == nil && !r.awake, "the host didn't know yet")
    }

    @Test func offAfterEveryEnd() async {
        let r = Rig()
        await r.records()
        await r.host(.off(why: 2))
        #expect(!r.isOpen && r.mic.isOn == false && r.said.last == "Your microphone was turned off on the PC.")
        r.mic.toggle()
        await r.host(.off(why: 1))
        #expect(r.mic.isOn == false && r.said.last == "The PC can’t take a microphone now.")
        // The host takes none any more.
        await r.records()
        #expect(r.isOpen)
        r.mic.received(.caps([]))
        await r.settle()
        #expect(!r.isOpen && r.mic.isOn == nil && r.mic.sign == nil)
        // Its device went away.
        await r.records()
        r.failed?("The microphone is gone.")
        await r.settle()
        #expect(!r.isOpen && r.mic.isOn == false && r.said.last == "The microphone is gone." && Self.bytes(r.sent).last == Self.off.encoded)
        // The connection ended.
        await r.records()
        #expect(r.isOpen)
        r.mic.end()
        await r.settle()
        #expect(!r.isOpen && r.mic.isOn == nil && !r.awake)
        await r.records()
        #expect(!r.isOpen)
    }

    /// Only the answer to "off" says "off, by you" to somebody who has turned it on again.
    @Test func aHostCannotKeepItWaiting() async {
        var r = Rig()
        await r.records()
        r.mic.toggle()
        r.mic.toggle()
        #expect(Self.bytes(r.sent) == Self.bytes([Self.on, Self.off, Self.on]))
        await r.host(.off(why: 0))
        #expect(r.mic.isOn == true && r.mic.sign == false)
        await r.host(.on)
        await r.host(.off(why: 0))
        #expect(r.mic.isOn == false && r.mic.sign == nil)
        await r.host(.recording)
        #expect(!r.isOpen)

        r = Rig(answer: 0.1)
        r.mic.received(.caps(.microphone))
        r.mic.toggle()
        #expect(r.mic.sign == false)
        await r.goesOff()
        #expect(r.mic.isOn == false && r.mic.sign == nil && Self.bytes(r.sent) == Self.bytes([Self.on, Self.off]))
        #expect(r.said == ["Your microphone is off, because the PC doesn’t answer."])
        await r.host(.recording)
        #expect(!r.isOpen, "too late")
        // An answer in time counts for as long as it is on.
        await r.records()
        try? await Task.sleep(nanoseconds: 300_000_000)
        #expect(r.isOpen && r.mic.sign == true)
        r.mic.end()
        await r.settle()
    }

    @Test func offWhenNobodyMayBeHere() async {
        let r = Rig()
        for (locked, why) in [(true, "this Mac was locked"), (nil, "Glide can’t tell whether this Mac is locked")] as [(Bool?, String)] {
            await r.records()
            #expect(r.isOpen)
            r.locked = locked
            await r.goesOff()
            #expect(!r.isOpen && r.mic.isOn == false && r.mic.sign == nil && r.said.last == "Your microphone is off, because \(why).")
            #expect(Self.bytes(r.sent).last == Self.off.encoded)
            // Never opened before it is clear, and it doesn't come on by itself.
            let opened = r.opened
            await r.records()
            #expect(!r.isOpen && r.opened == opened && r.mic.isOn == false)
            r.locked = false
            try? await Task.sleep(nanoseconds: 50_000_000)
            #expect(r.mic.isOn == false)
        }
    }

    /// Turned off at the host while "off" and "on" from here were on their way to it.
    @Test func twoThatCrossAgreeInTheEnd() async {
        let r = Rig()
        await r.records()
        r.mic.toggle()
        r.mic.toggle()
        r.sent = []
        await r.host(.off(why: 2))
        #expect(r.mic.isOn == false && r.sent.isEmpty)
        // It may leave out its answer to "off".
        for _ in 0..<3 { await r.host(.on) }
        #expect(Self.bytes(r.sent) == Self.bytes([Self.off]), "once")
        await r.host(.off(why: 0))
        // An ordinary "off" that the host hasn't heard yet says enough.
        await r.records()
        r.mic.toggle()
        r.sent = []
        await r.host(.on)
        await r.host(.recording)
        #expect(r.sent.isEmpty && r.mic.isOn == false)
        // Not without end either.
        for _ in 0..<1000 {
            r.mic.received(.micState(.off(why: 0)))
            r.mic.received(.micState(.on))
        }
        #expect(r.sent.count < 30)
    }

    /// The main thread is busy, or macOS slows it down: the last answer about the lock doesn't count for long.
    @Test func anOldAnswerAboutTheLockExpires() async {
        let r = Rig(every: 60)
        await r.records()
        r.sent = []
        r.hear?(0, [Float](repeating: 0.1, count: 2400))
        r.mic.queue.sync {}
        #expect(r.sent.count == 2)
        r.now += .seconds(1.4)
        r.hear?(50_000, [Float](repeating: 0.1, count: 1920))
        r.mic.queue.sync {}
        #expect(r.sent.count == 4)
        r.now += .seconds(0.2)
        r.hear?(90_000, [Float](repeating: 0.1, count: 2400))
        r.mic.queue.sync {}
        #expect(r.sent.count == 4 && r.mic.isOn == true)
        r.mic.end()
        await r.settle()
    }

    @Test func aHostCannotOpenAndCloseItAllTheTime() async {
        let r = Rig()
        await r.records()
        for _ in 0..<1000 {
            r.mic.received(.micState(.on))
            r.mic.received(.micState(.recording))
            r.mic.received(.micState(.recording))
        }
        await r.settle()
        #expect(r.opened < 20 && !r.isOpen && r.mic.isOn == false && Self.bytes(r.sent) == Self.bytes([Self.on, Self.off]))
        #expect(r.said.last == "The PC keeps starting and stopping your microphone. It is off now.")
    }

    /// What was heard before the click, and waits for its turn.
    @Test func nothingIsSentAfterOff() async {
        let r = Rig()
        await r.records()
        r.sent = []
        for i in 0..<10 { r.hear?(UInt64(i) * 50_000, [Float](repeating: 0.1, count: 2400)) }
        r.mic.queue.sync {}
        let before = r.sent.count
        r.mic.queue.suspend()
        r.hear?(500_000, [Float](repeating: 0.1, count: 2400))
        r.mic.toggle()
        r.mic.queue.resume()
        await r.settle()
        #expect(before > 0 && r.sent.count == before + 1 && Self.bytes(r.sent).last == Self.off.encoded)
    }

    @Test func saysWhyItHearsNothingAndNeverSendsLate() async {
        let r = Rig()
        r.refused = "not allowed"
        r.mic.received(.caps(.microphone))
        r.mic.toggle()
        #expect(r.mic.isOn == false && r.said == ["not allowed"] && r.sent.isEmpty)
        r.refused = nil
        r.broken = "This Mac has no microphone."
        await r.records()
        #expect(r.mic.isOn == false && r.said.last == "This Mac has no microphone." && Self.bytes(r.sent).last == Self.off.encoded)
        r.broken = nil
        await r.records()
        r.sent = []
        r.stuck = true
        r.hear?(0, [Float](repeating: 0.1, count: 2400))
        await r.settle()
        r.stuck = false
        r.hear?(50_000, [Float](repeating: 0.1, count: 960))
        await r.settle()
        guard r.sent.count == 1, case let .sound(.micFrame(seq, _, _)) = r.sent[0] else { Issue.record("\(r.sent)"); return }
        #expect(seq == 2, "what didn't fit is left out, not kept for later")
        r.mic.end()
        await r.settle()
    }
}
