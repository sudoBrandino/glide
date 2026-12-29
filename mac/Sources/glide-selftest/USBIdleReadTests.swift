import Foundation
import GlideCore

// Through the real controller, host channel and viewer gate. The fake driver pauses the
// same ring message repeatedly. No timer or hardware is needed to reach either limit.
func usbIdleReadTests(_ rec: USBRecording) {
    let mib = Int(USB.urbMax)

    func idle(_ length: Int) -> (CIHarness, USBCIEndpointRef, UInt64) {
        let h = CIHarness(rec.fidoCCID)
        h.bringUp()
        let ep = h.createEndpoint(length == 64 ? 0x81 : 0x82, type: length == 64 ? 3 : 2)
        let key = h.driver.normal(ep, length: length)
        h.doorbell(ep)
        let limit = min(USB.unconfirmed, Int(USB.unconfirmedBytes) / length)
        for _ in 1..<limit {
            h.endpointCommand(USBCI.endpointPause, ep)
            h.doorbell(ep)
        }
        return (h, ep, key)
    }

    // The old host stopped sending at polls 21, 321 and 1089 respectively. Keep one IN
    // pending past all three points, then prove a real reply restores normal cancellation.
    for length in [mib, 64 << 10, 64] {
        let (h, ep, key) = idle(length)
        let v = h.viewer, d = h.driver
        let before = h.commandsAtViewer, pending = v.pendingIn
        for _ in 0..<2200 {
            h.endpointCommand(USBCI.endpointPause, ep)
            h.doorbell(ep)
        }
        check(h.commandsAtViewer == before && pending.count == 1 && v.pendingIn == pending
              && !v.gate.blocked && v.gate.failure == nil && v.gate.replies.pending.count == 1
              && v.gate.replies.pending.bytes == UInt64(length) && d.completions.isEmpty && h.core.inFlight(ep),
              "usb idle: \(length) bytes, repeated pauses keep exactly one read live")
        guard let seq = v.pendingIn.first else { continue }
        v.pendingIn.removeFirst()
        let data = Data([0x23, 0x45])
        v.chunk = 7
        v.sendReplies(USBIP.retSubmit(seqnum: seq, status: 0, actual: 2, data: data))
        h.run()
        check(d.buffers[key] == data && d.completions.count == 1 && d.completions.first?.status == .success
              && v.gate.replies.pending.count == 0 && h.host.isPresented(1),
              "usb idle: \(length) bytes, first input completes the resumed read once")
        d.normal(ep, length: length)
        h.doorbell(ep)
        h.endpointCommand(USBCI.endpointPause, ep)
        check(h.commandsAtViewer == before + 2 && v.pendingIn.isEmpty && v.gate.replies.pending.count == 0,
              "usb idle: \(length) bytes, same-endpoint completion makes room for unlinks again")
    }

    // A reply that starts during the pause must never reach the buffer, even if only
    // part of its header or body was received by the time the doorbell arrived.
    for split in [7, USBIP.headerSize + 1, USBIP.headerSize + 2] {
        let (h, ep, key) = idle(mib)
        let v = h.viewer
        h.endpointCommand(USBCI.endpointPause, ep)
        guard let seq = v.pendingIn.first else { check(false, "usb idle: paused read still outstanding"); continue }
        v.pendingIn.removeFirst()
        v.holdUnlinks = true
        let late = USBIP.retSubmit(seqnum: seq, status: 0, actual: 2, data: Data([1, 2]))
        v.sendReplies(late.prefix(split))
        h.run()
        h.doorbell(ep)
        if split < late.count { v.sendReplies(late.dropFirst(split)) }
        v.releaseUnlinks()
        h.run()
        check(h.driver.buffers[key] == Data() && h.driver.completions.isEmpty && v.pendingIn.count == 1
              && v.pendingIn.first != seq && v.gate.failure == nil && h.host.isPresented(1),
              "usb idle: reply split at \(split) during a pause is discarded and a fresh read starts")
    }

    // The slot address alone isn't an identity. Even without SetNextTransfer, a changed
    // buffer must force an unlink, with the new read held behind the tombstone.
    do {
        let (h, ep, key) = idle(mib)
        let v = h.viewer
        h.endpointCommand(USBCI.endpointPause, ep)
        let next = key + 1
        h.driver.rings[ep]?.messages[0].m.data1 = next
        v.holdUnlinks = true
        h.doorbell(ep)
        check(v.pendingIn.isEmpty && v.heldUnlinks.count == USBIP.headerSize, "usb idle: changed ring slot unlinks before reuse")
        v.releaseUnlinks()
        h.run()
        check(v.pendingIn.count == 1 && h.driver.buffers[key] == Data() && h.driver.buffers[next] == nil,
              "usb idle: only a fresh read may target the replacement buffer")
    }

    for command in [USBCI.endpointReset, USBCI.endpointSetNextTransfer, USBCI.endpointDestroy, USBCI.devicePause] {
        let (h, ep, key) = idle(mib)
        h.endpointCommand(USBCI.endpointPause, ep)
        let before = h.commandsAtViewer
        if command == USBCI.devicePause { h.command(command, data0: 1) } else { h.endpointCommand(command, ep) }
        check(h.commandsAtViewer == before + 1 && h.viewer.pendingIn.isEmpty && h.driver.completions.isEmpty
              && h.driver.buffers[key] == Data(), "usb idle: command \(command) still aborts the kept read")
    }

    // Keeping IN does not disturb OUT. If a reset follows, both directions must still
    // unlink, and an OUT that beat the unlink must never be sent twice.
    do {
        let (h, ep, _) = idle(mib)
        let out = h.createEndpoint(0x02, type: 2), v = h.viewer
        v.holdOut = true
        h.driver.normal(out, length: 1, out: Data([7]))
        h.doorbell(out)
        let before = h.commandsAtViewer
        h.endpointCommand(USBCI.endpointPause, ep)
        check(h.commandsAtViewer == before && v.heldOuts.count == 1, "usb idle: keeping IN leaves its sibling alone")
        let seq = v.heldOuts.first ?? 0
        v.heldOuts.removeAll()
        v.holdUnlinks = true
        h.endpointCommand(USBCI.endpointReset, ep)
        v.sendReplies(USBIP.retSubmit(seqnum: seq, status: 0, actual: 1))
        v.releaseUnlinks()
        h.run()
        check(h.commandsAtViewer == before + 2 && v.outs.count == 1 && v.gate.failure == nil
              && h.driver.completions.map(\.ep) == [out] && h.driver.completions.first?.status == .success,
              "usb idle: reset unlinks both directions and preserves a completed OUT")
    }

    do {
        let (h, ep, key) = idle(mib)
        h.endpointCommand(USBCI.endpointPause, ep)
        let seq = h.viewer.pendingIn.first ?? 0
        h.host.setOffer(.none)
        h.run()
        h.host.receive(.data(device: 1, data: USBIP.retSubmit(seqnum: seq, status: 0, actual: 1, data: Data([1]))))
        h.run()
        check(h.host.attached.isEmpty && !h.core.inFlight(ep) && h.driver.buffers[key] == Data() && h.driver.completions.isEmpty,
              "usb idle: withdrawing the offer drops the kept read and ignores late input")
    }

    // Mandatory aborts can still reach the real cap. No reply could free the next read.
    // Exercise both orders of the last unlink reply and the doorbell for that read.
    for delayed in [false, true] {
        let (h, ep, _) = idle(mib)
        for n in 0...Int(USB.maxPendingBytes) / mib {
            h.viewer.holdUnlinks = delayed && n == Int(USB.maxPendingBytes) / mib
            h.endpointCommand(USBCI.endpointReset, ep)
            h.doorbell(ep)
        }
        h.viewer.releaseUnlinks()
        h.run()
        check(h.viewer.gate.replies.pending.bytes == USB.maxPendingBytes && h.viewer.pendingIn.isEmpty
              && !h.viewer.gate.blocked && h.driver.completions.count == 1 && h.driver.completions.first?.status == .error
              && !h.core.inFlight(ep), "usb idle: real aborts exhaust the budget and fail locally (delayed unlink \(delayed))")
    }
}
