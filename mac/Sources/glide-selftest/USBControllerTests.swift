import Foundation
import GlideCore

// The virtual host controller's logic (GlideCore/USBVirtualController.swift) without
// IOUSBHostControllerInterface: a fake driver keeps each endpoint's transfer ring in an array and
// plays the state machines' rules as the SDK headers describe them, and macOS's side is a script of
// commands, ring messages and doorbells. Behind the controller are the real HostUSBDevices and the
// mock viewer of USBTests.swift (the gate and a recorded YubiKey), so every transfer crosses the
// same USB/IP stream a session carries.

/// IOUSBHostControllerInterface and its state machines, as far as the controller logic uses them.
final class FakeCIDriver: USBCIDriver {
    struct Ring {
        var messages: [(id: UInt64, m: USBCIMessage)] = []
        /// The state machine's current message: the first not yet completed.
        var head = 0
        /// Past the NoResponse messages the driver passed over (as the adapter's cursor), with
        /// the bytes they moved.
        var cursor: Int?
        var carried = 0
        var active = false
        var halted = false
    }

    struct Completion: Equatable {
        var ep: USBCIEndpointRef
        var id: UInt64
        var status: USBCI.Status
        var length: Int
    }

    var rings: [USBCIEndpointRef: Ring] = [:]
    var buffers: [UInt64: Data] = [:]
    var descriptors: [UInt64: [UInt8]] = [:]
    var completions: [Completion] = []
    /// Messages whose completion is refused (as the state machine does when one doesn't match),
    /// and how many times one was.
    var refuse: Set<UInt64> = []
    var refusals = 0
    var responses: [(type: UInt8, status: USBCI.Status)] = []
    var unowned: [(type: UInt8, status: USBCI.Status)] = []
    var addresses: [UInt8] = []
    var devices = Set<UInt8>()
    var powered: [Int: Bool] = [:]
    var connected: [Int: Bool] = [:]
    var connectEvents: [(port: Int, on: Bool)] = []
    var links: [(port: Int, state: USBCI.LinkState, speed: USBCI.Speed)] = []
    var frames: [Bool] = []
    var refuseInspect = Set<UInt8>()
    private var nextId: UInt64 = 0x1000

    func inspect(_ c: USBCIMessage) -> Bool { !refuseInspect.contains(c.type) }

    func respond(_ c: USBCIMessage, status: USBCI.Status) {
        responses.append((c.type, status))
        guard status == .success else { return }
        let ref = USBCIEndpointRef(c)
        switch c.type {
        case USBCI.endpointPause: rings[ref]?.active = false
        case USBCI.endpointReset: rings[ref]?.halted = false; rings[ref]?.active = false; rings[ref]?.cursor = nil
        case USBCI.endpointSetNextTransfer: rings[ref]?.active = false; rings[ref]?.cursor = nil
        default: break
        }
    }

    func respondFrame(_ c: USBCIMessage, status: USBCI.Status) { responses.append((c.type, status)) }
    func respondUnowned(_ c: USBCIMessage, status: USBCI.Status) { unowned.append((c.type, status)) }
    func createDevice(_ c: USBCIMessage) -> Bool { true }
    func respondDeviceCreate(_ c: USBCIMessage, status: USBCI.Status, address: UInt8) {
        responses.append((c.type, status)); addresses.append(address); devices.insert(address)
    }
    func destroyDevice(_ address: UInt8) { devices.remove(address) }
    func createEndpoint(_ c: USBCIMessage) -> Bool { rings[USBCIEndpointRef(c)] = Ring(); return true }
    func destroyEndpoint(_ ep: USBCIEndpointRef) { rings[ep] = nil }
    func descriptor(_ c: USBCIMessage) -> [UInt8] { descriptors[c.data1] ?? [] }

    func setPortPowered(_ port: Int, _ on: Bool) { powered[port] = on }
    func setPortConnected(_ port: Int, _ on: Bool) {
        guard powered[port] == true else { return }  // as the port state machine: no connection on an unpowered port
        connected[port] = on; connectEvents.append((port, on))
    }
    func updateLink(_ port: Int, state: USBCI.LinkState, speed: USBCI.Speed) { links.append((port, state, speed)) }

    func processDoorbell(_ ep: USBCIEndpointRef, _ doorbell: UInt32) -> Bool {
        guard var r = rings[ep], !r.halted else { return false }
        r.active = true
        rings[ep] = r
        return true
    }

    func currentTransfer(_ ep: USBCIEndpointRef) -> (id: UInt64, message: USBCIMessage)? {
        guard let r = rings[ep], r.active else { return nil }
        let i = r.cursor ?? r.head
        guard i < r.messages.count else { return nil }
        return (r.messages[i].id, r.messages[i].m)
    }

    func readBuffer(_ m: USBCIMessage, count: Int) -> Data { Data((buffers[m.data1] ?? Data()).prefix(count)) }
    func writeBuffer(_ m: USBCIMessage, _ data: Data) { buffers[m.data1] = Data(data.prefix(m.transferLength)) }

    /// As the adapter: a NoResponse message is passed over (the state machine would refuse its
    /// completion), its length carried to the next message that wants a response; after an error
    /// the NoResponse messages up to that one are passed over and it reports the error.
    func completeCurrent(_ ep: USBCIEndpointRef, status: USBCI.Status, length: Int) -> Bool {
        guard var r = rings[ep], r.active else { return false }
        var i = r.cursor ?? r.head, total = r.carried + length
        guard i < r.messages.count else { return false }
        while r.messages[i].m.noResponse {
            if status == .success || i + 1 >= r.messages.count {
                guard status == .success else { return false }
                r.cursor = i + 1
                r.carried = total
                rings[ep] = r
                return true
            }
            i += 1
            total = 0
        }
        if refuse.contains(r.messages[i].id) { refusals += 1; return false }  // nothing moves
        completions.append(Completion(ep: ep, id: r.messages[i].id, status: status, length: total))
        r.head = i + 1
        r.cursor = nil
        r.carried = 0
        if status != .success { r.active = false; r.halted = true }  // control, bulk, interrupt halt on an error
        rings[ep] = r
        return true
    }

    func frameUpdates(_ on: Bool) { frames.append(on) }

    // MARK: building rings

    private func id() -> UInt64 { nextId += 0x10; return nextId }

    @discardableResult
    func append(_ ep: USBCIEndpointRef, _ type: UInt8, data0: UInt32 = 0, data1: UInt64 = 0, noResponse: Bool = false) -> UInt64 {
        let i = id()
        let control = UInt32(type) | USBCI.controlValid | (noResponse ? USBCI.controlNoResponse : 0)
        rings[ep, default: Ring()].messages.append((i, USBCIMessage(control: control, data0: data0, data1: data1)))
        return i
    }

    /// A Normal message with its own buffer (OUT data, or room for IN data); returns the buffer key.
    @discardableResult
    func normal(_ ep: USBCIEndpointRef, length: Int, out: Data? = nil, noResponse: Bool = false) -> UInt64 {
        let key = id() << 8
        buffers[key] = out ?? Data()
        append(ep, USBCI.normalTransfer, data0: UInt32(length), data1: key, noResponse: noResponse)
        return key
    }

    /// A control transfer: Setup, a data stage when wLength > 0, Status. Returns the data buffer
    /// key. `noResponse`: Setup and the data stage are marked NoResponse (only Status is answered).
    @discardableResult
    func control(_ ep: USBCIEndpointRef, _ setup: [UInt8], out: Data? = nil, noResponse: Bool = false) -> UInt64? {
        append(ep, USBCI.setupTransfer, data1: USBCIMessage.setup(setup), noResponse: noResponse)
        let wLength = Int(setup[6]) | Int(setup[7]) << 8
        let key = wLength > 0 ? normal(ep, length: wLength, out: out, noResponse: noResponse) : nil
        append(ep, USBCI.statusTransfer)
        return key
    }
}

/// macOS (the fake), the controller logic, the host's device channels and the mock viewer.
final class CIHarness {
    let host = HostUSBDevices(negotiated: true)
    let driver = FakeCIDriver()
    let core: USBVirtualHostController
    let glue: USBRedirectHost
    let viewer: MockUSBViewer
    var log: [String] = []
    var work = 0
    private var flushing = false, flushAgain = false

    static let ep0 = USBCIEndpointRef(device: 1, endpoint: 0)

    init(_ d: USBRecording.Device) {
        core = USBVirtualHostController(driver: driver)
        glue = USBRedirectHost(devices: host, controller: core)
        viewer = MockUSBViewer(d)
        core.devices = host
        core.onWork = { [unowned self] in self.work += 1; self.flush() }
        core.log = { [unowned self] in self.log.append($0) }
        host.setOffer(USBPolicy.offer(settings: USBSettings(enabled: true), permissions: nil, controller: core))
    }

    /// What SessionUSB.flush does on the controller's onWork: deliver the events (completions
    /// included, so they reach the controller inside the command that caused them) and write
    /// what is queued; a reentrant call runs once more after.
    func flush() {
        if flushing { flushAgain = true; return }
        flushing = true
        defer { flushing = false }
        repeat {
            flushAgain = false
            glue.pump()
            while let m = host.pollControl() { viewer.receive(m) }
            while let m = host.pollData() { viewer.receive(m) }
        } while flushAgain
    }

    func run() {
        for _ in 0..<100_000 {
            var moved = false
            glue.pump()
            while let m = host.pollControl() { viewer.receive(m); moved = true }
            while let m = host.pollData() { viewer.receive(m); moved = true }
            let batch = viewer.out
            viewer.out = []
            for m in batch { host.receive(m); moved = true }
            glue.pump()
            if !moved { return }
        }
    }

    func command(_ type: UInt8, data0: UInt32 = 0, data1: UInt64 = 0) {
        core.handle(command: USBCIMessage(control: UInt32(type) | USBCI.controlValid, data0: data0, data1: data1))
        run()
    }

    func endpointCommand(_ type: UInt8, _ ep: USBCIEndpointRef, data1: UInt64 = 0) {
        command(type, data0: UInt32(ep.device) | UInt32(ep.endpoint) << 8, data1: data1)
    }

    func doorbell(_ ep: USBCIEndpointRef) {
        core.doorbells([UInt32(ep.device) | UInt32(ep.endpoint) << 8])
        run()
    }

    /// Power on, start, power every port, attach the viewer's device, then what macOS does when it
    /// sees the connection: reset the port, create the device and its control endpoint.
    func bringUp() {
        command(USBCI.controllerPowerOn)
        command(USBCI.controllerStart)
        for p in 1...USBVirtualHostController.portCount { command(USBCI.portPowerOn, data0: UInt32(p)) }
        host.receive(.attach(viewer.dev.attach))
        run()
        command(USBCI.portReset, data0: 1)
        command(USBCI.deviceCreate, data0: 1)
        endpointCommand(USBCI.endpointCreate, Self.ep0)
    }

    /// An endpoint with its descriptor (type 2 bulk, 3 interrupt).
    func createEndpoint(_ address: UInt8, type: UInt8, interval: UInt8 = 10) -> USBCIEndpointRef {
        let ep = USBCIEndpointRef(device: 1, endpoint: address)
        let key = UInt64(0xD000 + Int(address))
        driver.descriptors[key] = [7, 5, address, type, 64, 0, interval]
        endpointCommand(USBCI.endpointCreate, ep, data1: key)
        return ep
    }

    /// Submits the viewer has received so far (from the gate's count).
    var commandsAtViewer: Int { viewer.gate.commands }
}

func usbControllerTests(_ rec: USBRecording) {
    print("usb controller (IOUSBHostControllerInterface logic, fake driver):")
    usbCIEncodingTests()
    usbCIEnumerationTests(rec)
    usbCIAbortTests(rec)
    usbIdleReadTests(rec)
    usbCIDetachTests(rec)
}

// MARK: - Encoding, mapping, clock

private func usbCIEncodingTests() {
    let caps = USBCI.capabilities(ports: 8)
    check(caps.count == 9 && caps[0].type == USBCI.controllerCapabilities && (caps[0].control >> 16) & 0xF == 8
          && caps[0].valid && caps[0].noResponse && caps[0].data0 == 2 | 3 << 4
          && (1...8).allSatisfy { caps[$0].type == USBCI.portCapabilities && Int((caps[$0].control >> 16) & 0xF) == $0 && caps[$0].data0 == 112 },
          "usb ci: capabilities: 8 ports, 4 s command timeout, 8 ms latency, 900 mA per port")
    let setup: [UInt8] = [0x80, 6, 0, 1, 0, 0, 18, 0]
    let m = USBCIMessage(control: UInt32(USBCI.setupTransfer) | USBCI.controlValid, data1: USBCIMessage.setup(setup))
    check(m.setupPacket == setup && m.type == USBCI.setupTransfer && m.valid && !m.noResponse,
          "usb ci: a setup message's data1 holds the setup packet little-endian")
    let c = USBCIMessage(control: UInt32(USBCI.endpointCreate), data0: 0x8103)
    check(c.deviceAddress == 3 && c.endpointAddress == 0x81 && USBCIEndpointRef(doorbell: 0x0002_8205) == USBCIEndpointRef(device: 5, endpoint: 0x82)
          && USBCIMessage(data0: 0x00_0035).rootPort == 5 && USBCIMessage(data0: 0x00_0035).route == 3,
          "usb ci: device, endpoint, port and route fields; doorbells ignore the stream id")
    check(USBCI.speed(usbip: USB.speedLow) == .low && USBCI.speed(usbip: USB.speedFull) == .full && USBCI.speed(usbip: USB.speedHigh) == .high
          && USBCI.speed(usbip: USB.speedSuper) == nil && USBCI.Speed.full.rawValue == 1 && USBCI.Speed.low.rawValue == 2,
          "usb ci: USB/IP speeds map to the controller's (whose full is 1 and low 2); SuperSpeed isn't presented")
    check(USBCI.status(usbip: 0) == .success && USBCI.status(usbip: -121) == .success && USBCI.status(usbip: USBIP.epipe) == .stallError
          && USBCI.status(usbip: USBIP.econnreset) == .endpointStopped && USBCI.status(usbip: -2) == .endpointStopped
          && USBCI.status(usbip: -71) == .protocolError && USBCI.status(usbip: -75) == .overrunError && USBCI.status(usbip: -110) == .timeout
          && USBCI.status(usbip: -19) == .offline && USBCI.status(usbip: -5) == .error,
          "usb ci: USB/IP statuses map to completion statuses (short packets succeed, a stall stalls)")
    check(USBVirtualHostController.endpointInfo(0x81, [7, 5, 0x81, 3, 64, 0, 10]).map { $0.kind == .interrupt && $0.interval == 10 } == true
          && USBVirtualHostController.endpointInfo(0x02, [9, 2, 16, 0, 1, 1, 0, 0x80, 50, 7, 5, 0x02, 2, 64, 0, 0]).map { $0.kind == .bulk && $0.interval == 1 } == true
          && USBVirtualHostController.endpointInfo(0, []).map { $0.kind == .control } == true
          && USBVirtualHostController.endpointInfo(0x83, [7, 5, 0x81, 3, 64, 0, 10]) == nil,
          "usb ci: endpoint type and interval from an endpoint descriptor or a synthetic configuration; endpoint 0 needs none")
    var clock = USBFrameClock(origin: 1000, ticksPerMs: 24_000)
    let a = clock.next(1000 + 24_000 * 5 + 7), b = clock.next(1000 + 24_000 * 5 + 900), c2 = clock.next(1000 + 24_000 * 7)
    check(a?.frame == 5 && a?.timestamp == 1000 + 24_000 * 5 && b == nil && c2?.frame == 7 && clock.untilNext(1000 + 24_000 * 7 + 4000) == 20_000,
          "usb ci: the frame clock reports each 1 ms frame once, stamped with the tick it began on")
}

// MARK: - Enumeration and transfers

private func usbCIEnumerationTests(_ rec: USBRecording) {
    let h = CIHarness(rec.fidoCCID), d = h.driver, ep0 = CIHarness.ep0
    check(h.core.isAvailable && h.host.offer.canStart && h.host.offer.maxDevices == 8 && h.host.offer.speeds == USB.speedsV1,
          "usb ci: a working controller is offered: 8 devices, low, full and high speed")
    h.bringUp()
    check(d.frames == [true] && d.powered.count == 8 && d.connected[1] == true && h.core.port(of: 1) == 1,
          "usb ci: started (frame updates on), every port powered, the checked device connected on port 1")
    check(d.links.last.map { $0.port == 1 && $0.state == .u0 && $0.speed == .full } == true
          && d.responses.contains { $0.type == USBCI.portReset && $0.status == .success },
          "usb ci: a port reset is answered here (link U0 at the device's speed)")
    check(d.addresses == [1] && h.core.address(of: 1) == 1 && h.core.hasEndpoint(ep0), "usb ci: DeviceCreate assigns address 1; endpoint 0 is control")

    let beforeEnum = h.commandsAtViewer
    func controlIn(_ setup: [UInt8]) -> (key: UInt64, done: [FakeCIDriver.Completion]) {
        let n = d.completions.count
        let key = d.control(ep0, setup)!
        h.doorbell(ep0)
        return (key, Array(d.completions[n...]))
    }
    // The device descriptor: Setup at once, the data stage through USB/IP, Status at once.
    let dev = controlIn(USBTransfer.getDescriptor(type: 1, index: 0, length: 18))
    check(dev.done.map(\.status) == [.success, .success, .success] && dev.done.map(\.length) == [0, 18, 0]
          && d.buffers[dev.key] == Data(rec.fidoCCID.device) && h.commandsAtViewer == beforeEnum + 1,
          "usb ci: GET_DESCRIPTOR(device): one USB/IP submit, the data written to the stage's buffer, three completions")
    // SET_ADDRESS never crosses (§8.4).
    let n0 = d.completions.count, c0 = h.commandsAtViewer
    d.control(ep0, [0x00, 0x05, 1, 0, 0, 0, 0, 0])
    h.doorbell(ep0)
    check(d.completions.count == n0 + 2 && d.completions[n0...].allSatisfy { $0.status == .success } && h.commandsAtViewer == c0,
          "usb ci: SET_ADDRESS completes here, nothing sent to the PC")
    let short = controlIn(USBTransfer.getDescriptor(type: 2, index: 0, length: 9))
    let total = Int(rec.fidoCCID.configs[0][2]) | Int(rec.fidoCCID.configs[0][3]) << 8
    let full = controlIn(USBTransfer.getDescriptor(type: 2, index: 0, length: UInt16(total + 64)))
    check(short.done.map(\.length) == [0, 9, 0] && full.done[1].length == total && d.buffers[full.key] == Data(rec.fidoCCID.configs[0]),
          "usb ci: configuration read short, then in full (a longer wLength gets what the device has)")
    // SET_CONFIGURATION: no data stage, so the Status message carries the zero-length submit.
    let n1 = d.completions.count, c1 = h.commandsAtViewer
    d.control(ep0, [0x00, 0x09, 1, 0, 0, 0, 0, 0])
    h.doorbell(ep0)
    check(d.completions[n1...].map(\.status) == [.success, .success] && h.commandsAtViewer == c1 + 1,
          "usb ci: SET_CONFIGURATION goes to the device as one zero-length control submit")
    let rlen = rec.fidoCCID.reports[0]!.count
    let report = controlIn(USBTransfer.getDescriptor(type: 0x22, index: 0, length: UInt16(rlen), interface: 0))
    check(report.done.map(\.length) == [0, rlen, 0] && d.buffers[report.key] == Data(rec.fidoCCID.reports[0]!) && h.host.isPresented(1),
          "usb ci: the HID report descriptor is read (and checked by the host) without a detach")

    // Setup and data stage marked NoResponse: only Status is completed, with the data's length.
    let nR = d.completions.count, cR = h.commandsAtViewer
    let nrKey = d.control(ep0, USBTransfer.getDescriptor(type: 1, index: 0, length: 18), noResponse: true)!
    h.doorbell(ep0)
    check(d.completions.count == nR + 1 && d.completions.last.map { $0.status == .success && $0.length == 18 } == true
          && d.buffers[nrKey] == Data(rec.fidoCCID.device) && h.commandsAtViewer == cR + 1,
          "usb ci: NoResponse Setup and data stage are passed over; Status completes with the data stage's length")
    // A stall on a NoResponse data stage is reported on the Status message.
    let nR2 = d.completions.count
    d.control(ep0, [0x80, 6, 0, 0x0F, 0, 0, 5, 0], noResponse: true)  // BOS: the recording has none (the mock stalls)
    h.doorbell(ep0)
    check(d.completions.count == nR2 + 1 && d.completions.last?.status == .stallError && d.rings[ep0]?.halted == true,
          "usb ci: an error on a NoResponse data stage completes the transfer's Status message with it")
    h.endpointCommand(USBCI.endpointReset, ep0)
    h.endpointCommand(USBCI.endpointSetNextTransfer, ep0)

    // The driver refuses the data stage's completion after its result came back: the endpoint
    // stops; the message is still current, but the transfer is never submitted again.
    let cRf = h.commandsAtViewer, nRf = d.completions.count
    d.control(ep0, USBTransfer.getDescriptor(type: 1, index: 0, length: 18))
    let ring = d.rings[ep0]!.messages
    d.refuse = [ring[ring.count - 2].id]
    h.doorbell(ep0)
    check(h.commandsAtViewer == cRf + 1 && d.refusals == 1 && d.completions.count == nRf + 1,
          "usb ci: a refused completion blocks the endpoint: one submit, one refused completion (Setup completed before it)")
    h.core.complete(1, transfer: 0, status: 0, data: Data())  // unrelated work: nothing pumps the blocked endpoint
    h.run()
    check(h.commandsAtViewer == cRf + 1 && d.refusals == 1, "usb ci: other work doesn't pump a blocked endpoint")
    h.doorbell(ep0)
    check(h.commandsAtViewer == cRf + 1 && d.refusals == 2 && d.completions.count == nRf + 1,
          "usb ci: a doorbell unblocks it, but its data stage already ran: it is failed, never sent again (and blocks again when refused)")
    d.refuse = []
    h.endpointCommand(USBCI.endpointReset, ep0)
    d.rings[ep0]!.head = d.rings[ep0]!.messages.count
    d.rings[ep0]!.cursor = nil
    h.endpointCommand(USBCI.endpointSetNextTransfer, ep0)
    let cRf2 = h.commandsAtViewer
    d.control(ep0, USBTransfer.getDescriptor(type: 1, index: 0, length: 18))
    h.doorbell(ep0)
    check(h.commandsAtViewer == cRf2 + 1 && d.completions.last.map { $0.status == .success && $0.length == 0 } == true,
          "usb ci: after a reset the endpoint works again")

    // Two Normal messages in one control data stage: a fault, not a second submit.
    let nD = d.completions.count, cD = h.commandsAtViewer
    d.append(ep0, USBCI.setupTransfer, data1: USBCIMessage.setup(USBTransfer.getDescriptor(type: 1, index: 0, length: 18)))
    d.normal(ep0, length: 18)
    d.normal(ep0, length: 18)
    d.append(ep0, USBCI.statusTransfer)
    h.doorbell(ep0)
    check(d.completions[nD...].map(\.status) == [.success, .success, .error] && h.commandsAtViewer == cD + 1,
          "usb ci: a second data stage message in one control transfer faults")
    h.endpointCommand(USBCI.endpointReset, ep0)
    d.rings[ep0]!.head += 1  // past the Status of the faulted transfer
    h.endpointCommand(USBCI.endpointSetNextTransfer, ep0)

    // Isochronous endpoints are refused; a reset of an empty port succeeds.
    let isoKey = UInt64(0xD0FF)
    d.descriptors[isoKey] = [7, 5, 0x83, 1, 64, 0, 1]
    h.endpointCommand(USBCI.endpointCreate, USBCIEndpointRef(device: 1, endpoint: 0x83), data1: isoKey)
    check(!h.core.hasEndpoint(USBCIEndpointRef(device: 1, endpoint: 0x83))
          && d.responses.last.map { $0.type == USBCI.endpointCreate && $0.status == .badArgument } == true,
          "usb ci: an isochronous endpoint is refused at EndpointCreate")
    h.command(USBCI.portReset, data0: 2)
    check(d.responses.last.map { $0.type == USBCI.portReset && $0.status == .success } == true, "usb ci: PortReset on an empty port succeeds")

    // A port reset after enumeration stays local too.
    let c2 = h.commandsAtViewer
    h.command(USBCI.portReset, data0: 1)
    check(h.commandsAtViewer == c2, "usb ci: a later port reset sends nothing to the PC (usbipd-win has no reset)")

    // CTAPHID INIT: an interrupt IN left pending, the INIT on interrupt OUT, the IN's answer.
    let inEP = h.createEndpoint(0x81, type: 3), outEP = h.createEndpoint(0x01, type: 3)
    let inKey = d.normal(inEP, length: 64)
    h.doorbell(inEP)
    check(h.core.inFlight(inEP) && d.completions.last?.ep != inEP, "usb ci: an interrupt IN waits on the wire")
    d.normal(outEP, length: USBRecording.kernelInit.count, out: USBRecording.kernelInit)
    h.doorbell(outEP)
    let last2 = d.completions.suffix(2)
    check(h.viewer.outs.last == USBRecording.kernelInit && last2.map(\.ep) == [outEP, inEP] && last2.map(\.status) == [.success, .success]
          && last2.last?.length == USBRecording.kernelInitReply.count && d.buffers[inKey] == USBRecording.kernelInitReply,
          "usb ci: CTAPHID INIT: the OUT goes out, the pending IN completes with the recorded answer")

    // A stall: the completion stalls and the endpoint halts until the kernel resets it.
    let nS = d.completions.count
    d.control(ep0, [0x80, 6, 0, 0x0F, 0, 0, 5, 0])  // BOS: the recording has none (the mock stalls)
    h.doorbell(ep0)
    check(d.completions[nS...].map(\.status) == [.success, .stallError] && d.rings[ep0]?.halted == true,
          "usb ci: a stalled data stage completes with a stall and halts endpoint 0")
    h.endpointCommand(USBCI.endpointReset, ep0)
    d.rings[ep0]!.head += 1  // the kernel moves past the failed transfer's Status (SetNextTransfer)
    h.endpointCommand(USBCI.endpointSetNextTransfer, ep0)
    let again = controlIn(USBTransfer.getDescriptor(type: 1, index: 0, length: 8))
    check(again.done.map(\.length) == [0, 8, 0], "usb ci: after EndpointReset and SetNextTransfer, endpoint 0 works again")

    h.command(USBCI.controllerPause)
    check(d.frames.last == false && !h.core.active, "usb ci: ControllerPause stops frame updates")
    h.driver.refuseInspect = [USBCI.controllerStart]
    h.command(USBCI.controllerStart)
    check(d.responses.last.map { $0.type == USBCI.controllerStart && $0.status == .error } == true && !h.core.active,
          "usb ci: a command its state machine refuses is still answered (with an error)")
    h.command(0x17, data0: 1)
    h.command(USBCI.portReset, data0: 9)
    check(d.unowned.map(\.type) == [0x17, USBCI.portReset], "usb ci: an unknown command and a bad port get a raw answer, never silence")
}

// MARK: - Aborts

private func usbCIAbortTests(_ rec: USBRecording) {
    // EndpointPause unlinks the pending IN; nothing is completed; the doorbell that resumes the
    // endpoint submits the same message again.
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let inEP = h.createEndpoint(0x81, type: 3)
        d.normal(inEP, length: 64)
        h.doorbell(inEP)
        let c0 = h.commandsAtViewer, n0 = d.completions.count
        h.endpointCommand(USBCI.endpointPause, inEP)
        check(h.commandsAtViewer == c0 + 1 && d.completions.count == n0 && !h.core.inFlight(inEP) && h.viewer.pendingIn.isEmpty,
              "usb ci: EndpointPause unlinks the transfer on the wire and completes nothing")
        h.doorbell(inEP)
        check(h.commandsAtViewer == c0 + 2 && h.core.inFlight(inEP) && h.viewer.pendingIn.count == 1,
              "usb ci: the doorbell that resumes the endpoint submits the same message again")
    }
    // The reply wins the race with the unlink: the abort already completed the transfer, so its
    // data is dropped (nothing is written after the pause) and the resumed endpoint asks again.
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let inEP = h.createEndpoint(0x81, type: 3)
        let key = d.normal(inEP, length: 64)
        h.doorbell(inEP)
        let seq = h.viewer.pendingIn.removeFirst()
        let answer = Data(repeating: 0xAB, count: 64)
        h.viewer.holdUnlinks = true  // the RET_SUBMIT goes out before the RET_UNLINK
        h.core.handle(command: USBCIMessage(control: UInt32(USBCI.endpointPause) | USBCI.controlValid, data0: 1 | 0x81 << 8))
        h.viewer.sendReplies(USBIP.retSubmit(seqnum: seq, status: 0, actual: 64, data: answer))
        h.viewer.releaseUnlinks()
        h.run()
        let c0 = h.commandsAtViewer, n0 = d.completions.count
        check(d.buffers[key] == Data() && d.completions.count == n0, "usb ci: a reply that beat the unlink writes nothing into the paused endpoint's buffer")
        h.doorbell(inEP)
        check(d.completions.count == n0 && d.buffers[key] == Data() && h.commandsAtViewer == c0 + 1 && h.core.inFlight(inEP),
              "usb ci: on resume the message is submitted again; the dropped reply is never given to it")
    }
    // The aborted seqnum stays a tombstone until its RET_UNLINK: a new submit on the same endpoint
    // number waits for it, and a late RET_SUBMIT for it is consumed and dropped.
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let inEP = h.createEndpoint(0x81, type: 3)
        let key = d.normal(inEP, length: 64)
        h.doorbell(inEP)
        let seq = h.viewer.pendingIn.first ?? 0
        h.viewer.holdUnlinks = true
        let c0 = h.commandsAtViewer
        h.endpointCommand(USBCI.endpointPause, inEP)
        h.doorbell(inEP)
        check(h.commandsAtViewer == c0 + 1 && h.core.inFlight(inEP) && h.viewer.pendingIn.isEmpty,
              "usb ci: resumed before its RET_UNLINK, the endpoint's new submit waits behind the tombstone")
        h.viewer.releaseUnlinks()
        h.run()
        check(h.commandsAtViewer == c0 + 2 && h.viewer.pendingIn.count == 1 && h.viewer.pendingIn.first != seq,
              "usb ci: the RET_UNLINK ends the tombstone and the waiting submit goes out")
        h.viewer.sendReplies(USBIP.retSubmit(seqnum: h.viewer.pendingIn.removeFirst(), status: 0, actual: 64, data: Data(repeating: 0x5A, count: 64)))
        h.run()
        check(d.buffers[key] == Data(repeating: 0x5A, count: 64) && d.completions.last.map { $0.ep == inEP && $0.status == .success } == true,
              "usb ci: the new submit's reply completes the message")
    }
    // A transfer cancelled without this side asking completes with an error: the endpoint halts
    // and the kernel resets it (never an endless resubmit).
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let inEP = h.createEndpoint(0x81, type: 3)
        d.normal(inEP, length: 64)
        h.doorbell(inEP)
        let c0 = h.commandsAtViewer, n0 = d.completions.count
        let seq = h.viewer.pendingIn.removeFirst()
        h.viewer.sendReplies(USBIP.retSubmit(seqnum: seq, status: USBIP.econnreset, actual: 0))
        h.run()
        check(d.completions.count == n0 + 1 && d.completions.last.map { $0.ep == inEP && $0.status == .error } == true
              && h.commandsAtViewer == c0 && d.rings[inEP]?.halted == true && !h.core.inFlight(inEP),
              "usb ci: a transfer usbipd-win cancelled on its own completes with an error and halts the endpoint")
    }
    // Pausing one direction of an endpoint number unlinks the other's transfer too (usbipd-win
    // waits for an unlink of every pending submit on it), and that one is submitted again.
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let bin = h.createEndpoint(0x82, type: 2), bout = h.createEndpoint(0x02, type: 2)
        h.viewer.holdOut = true
        d.normal(bin, length: 64)
        h.doorbell(bin)
        d.normal(bout, length: 10, out: Data(repeating: 7, count: 10))
        h.doorbell(bout)
        let outs0 = h.viewer.outs.count, c0 = h.commandsAtViewer
        h.endpointCommand(USBCI.endpointPause, bin)
        check(h.commandsAtViewer == c0 + 3 && h.viewer.outs.count == outs0 + 1 && h.core.inFlight(bout) && !h.core.inFlight(bin),
              "usb ci: pausing bulk IN 2 also unlinks bulk OUT 2, and the OUT is submitted again")
        // Below the cancellation limits, each pause resubmits the cancelled sibling.
        let n0 = d.completions.count
        for k in 1...5 {
            h.doorbell(bin)
            h.endpointCommand(USBCI.endpointPause, bin)
            _ = k
        }
        check(d.completions.count == n0 && h.core.inFlight(bout) && !h.core.inFlight(bin),
              "usb ci: five more pauses of IN 2 resubmit OUT 2 each time, without failing it")
    }
    // The sibling's real result is kept: an OUT the device already took when the other direction
    // was paused completes as done and is never written twice.
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let bin = h.createEndpoint(0x82, type: 2), bout = h.createEndpoint(0x02, type: 2)
        h.viewer.holdOut = true
        d.normal(bin, length: 64)
        h.doorbell(bin)
        d.normal(bout, length: 10, out: Data(repeating: 7, count: 10))
        h.doorbell(bout)
        let outSeq = h.viewer.heldOuts.removeFirst()  // the device took it; its reply is on the way
        h.viewer.holdUnlinks = true
        let outs0 = h.viewer.outs.count, c0 = h.commandsAtViewer, n0 = d.completions.count
        h.endpointCommand(USBCI.endpointPause, bin)
        check(h.commandsAtViewer == c0 + 2 && h.core.inFlight(bout) && d.completions.count == n0,
              "usb ci: pausing IN 2 unlinks both directions; OUT 2 waits for its own result")
        h.viewer.sendReplies(USBIP.retSubmit(seqnum: outSeq, status: 0, actual: 10))
        h.viewer.releaseUnlinks()
        h.run()
        check(h.viewer.outs.count == outs0 && h.commandsAtViewer == c0 + 2 && !h.core.inFlight(bout)
              && d.completions.last.map { $0.ep == bout && $0.status == .success && $0.length == 10 } == true,
              "usb ci: OUT 2's RET_SUBMIT completes it (10 bytes); it is not sent again")
        h.doorbell(bin)
        check(h.commandsAtViewer == c0 + 3 && h.core.inFlight(bin), "usb ci: the paused IN goes again on resume")
    }
    // More aborts than USB.maxPending, with a transfer held on another endpoint: each unlink that
    // wins frees its endpoint's buffer (the submits carry their endpoint, §8.5 rule 7), so the
    // device keeps working.
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let inEP = h.createEndpoint(0x81, type: 3), bout = h.createEndpoint(0x02, type: 2)
        h.viewer.holdOut = true
        d.normal(bout, length: 10, out: Data(repeating: 7, count: 10))
        h.doorbell(bout)
        let key = d.normal(inEP, length: 64)
        let c0 = h.commandsAtViewer, rounds = USB.maxPending + 6
        for _ in 0..<rounds {
            h.doorbell(inEP)
            h.endpointCommand(USBCI.endpointPause, inEP)
        }
        h.doorbell(inEP)
        check(h.commandsAtViewer == c0 + 2 * rounds + 1 && h.core.inFlight(inEP) && h.viewer.pendingIn.count == 1,
              "usb ci: after \(rounds) pauses of interrupt IN 1 (an OUT held on bulk 2), its submit still goes out")
        if let seq = h.viewer.pendingIn.first {
            h.viewer.pendingIn.removeFirst()
            h.viewer.sendReplies(USBIP.retSubmit(seqnum: seq, status: 0, actual: 64, data: Data(repeating: 0x33, count: 64)))
            h.run()
        }
        check(d.buffers[key] == Data(repeating: 0x33, count: 64) && d.completions.last.map { $0.ep == inEP && $0.status == .success } == true,
              "usb ci: and its reply completes the message")
    }
    // A sibling's unlink holds its endpoint number too (issue #126 P3-2): IN 2 is paused while
    // OUT 2 is on the wire; IN 2's own unlink is answered first, but its resumed submit waits
    // until OUT 2's unlink is answered (usbipd-win aborts the whole endpoint number).
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let bin = h.createEndpoint(0x82, type: 2), bout = h.createEndpoint(0x02, type: 2)
        h.viewer.holdOut = true
        d.normal(bin, length: 64)
        h.doorbell(bin)
        d.normal(bout, length: 10, out: Data(repeating: 7, count: 10))
        h.doorbell(bout)
        h.viewer.holdUnlinks = true
        let c0 = h.commandsAtViewer
        h.endpointCommand(USBCI.endpointPause, bin)
        let one = USBIP.retUnlink(seqnum: 0, status: 0).count
        check(h.commandsAtViewer == c0 + 2 && h.viewer.heldUnlinks.count == 2 * one,
              "usb ci: pausing IN 2 with OUT 2 on the wire unlinks both")
        // IN 2's RET_UNLINK (sent first) ends its tombstone; OUT 2's is still unanswered.
        let first = h.viewer.heldUnlinks.prefix(one)
        h.viewer.heldUnlinks = Data(h.viewer.heldUnlinks.dropFirst(one))
        h.viewer.sendReplies(Data(first))
        h.run()
        h.doorbell(bin)
        check(h.commandsAtViewer == c0 + 2 && h.viewer.pendingIn.isEmpty && h.core.inFlight(bin),
              "usb ci: resumed while OUT 2's unlink is unanswered, IN 2's new submit waits")
        h.viewer.releaseUnlinks()
        h.run()
        check(h.viewer.pendingIn.count == 1 && h.core.inFlight(bin) && h.core.inFlight(bout),
              "usb ci: OUT 2's RET_UNLINK frees endpoint number 2: IN 2 goes out, OUT 2 is submitted again")
    }
    // EndpointDestroy of an active endpoint with an IN on the wire (issue #126 P3-1): only the
    // unlink goes out; the message is never submitted again from inside the destroy.
    for deviceDestroy in [false, true] {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let inEP = h.createEndpoint(0x81, type: 3)
        d.normal(inEP, length: 64)
        h.doorbell(inEP)
        h.viewer.holdUnlinks = true
        let c0 = h.commandsAtViewer, n0 = d.completions.count
        if deviceDestroy {
            h.command(USBCI.deviceDestroy, data0: 1)
        } else {
            h.endpointCommand(USBCI.endpointDestroy, inEP)
        }
        check(h.commandsAtViewer == c0 + 1 && h.viewer.pendingIn.isEmpty && d.completions.count == n0 && !h.core.hasEndpoint(inEP),
              "usb ci: \(deviceDestroy ? "DeviceDestroy" : "EndpointDestroy") of an active endpoint with an IN in flight sends only its unlink")
        h.viewer.releaseUnlinks()
        h.run()
        check(h.commandsAtViewer == c0 + 1 && h.viewer.pendingIn.isEmpty && d.completions.count == n0,
              "usb ci: and nothing is submitted after its RET_UNLINK")
    }
    // SetNextTransfer drops the transfer: its result goes nowhere.
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.bringUp()
        let inEP = h.createEndpoint(0x81, type: 3)
        d.normal(inEP, length: 64)
        h.doorbell(inEP)
        let n0 = d.completions.count
        h.endpointCommand(USBCI.endpointPause, inEP)
        h.endpointCommand(USBCI.endpointSetNextTransfer, inEP)
        h.endpointCommand(USBCI.endpointDestroy, inEP)
        check(d.completions.count == n0 && !h.core.hasEndpoint(inEP) && d.rings[inEP] == nil,
              "usb ci: SetNextTransfer and EndpointDestroy drop the transfer without a completion")
    }
}

// MARK: - Detach, failure

private func usbCIDetachTests(_ rec: USBRecording) {
    let h = CIHarness(rec.fidoCCID), d = h.driver
    h.bringUp()
    let inEP = h.createEndpoint(0x81, type: 3)
    d.normal(inEP, length: 64)
    h.doorbell(inEP)
    h.host.receive(.detach(device: 1, reason: USB.detached, detail: ""))
    h.run()
    check(d.connected[1] == false && d.connectEvents.last.map { $0.port == 1 && !$0.on } == true && h.core.port(of: 1) == nil && !h.core.inFlight(inEP),
          "usb ci: the viewer's UsbDetach disconnects the port (an unplug for macOS)")
    d.normal(inEP, length: 64)
    h.doorbell(inEP)
    check(d.completions.last.map { $0.ep == inEP && $0.status == .offline } == true, "usb ci: transfers on a device that left fail as offline")
    h.endpointCommand(USBCI.endpointDestroy, inEP)
    h.endpointCommand(USBCI.endpointDestroy, CIHarness.ep0)
    h.command(USBCI.deviceDestroy, data0: 1)
    check(d.devices.isEmpty && h.core.address(of: 1) == nil, "usb ci: DeviceDestroy frees the address")

    // Present before the ports are powered: connected when PortPowerOn comes.
    do {
        let h = CIHarness(rec.fidoCCID), d = h.driver
        h.host.receive(.attach(h.viewer.dev.attach))
        h.run()
        check(h.core.port(of: 1) == 1 && d.connected[1] == nil, "usb ci: a device presented on an unpowered port waits")
        h.command(USBCI.portPowerOn, data0: 1)
        check(d.connected[1] == true, "usb ci: PortPowerOn connects it")
    }

    // Port lines are capped (issue #126): a viewer attaching and detaching as fast as it likes
    // gets LineLimiter.perSecond of them a second, then one line for the rest.
    do {
        let h = CIHarness(rec.fidoCCID)
        var t: TimeInterval = 0
        h.core.now = { t }
        h.bringUp()
        let info = USBPresentedDevice(attach: h.viewer.dev.attach, categories: [], descriptors: [:])
        for i in 0..<40 {
            _ = h.core.present(100 + UInt32(i), info)
            h.core.remove(100 + UInt32(i), reason: 0)
        }
        let portLine = { (l: String) in l.contains(" on port ") || l.contains(" left port ") || l.contains(" has address ") }
        check(h.log.filter(portLine).count == LineLimiter.perSecond, "usb ci: at most \(LineLimiter.perSecond) port lines a second")
        t = 2
        _ = h.core.present(200, info)
        let note = LineLimiter.suppressedLine(80 + 2 - LineLimiter.perSecond, noun: "USB port line")
        check(h.log.suffix(2) == [note, "usb: device 200 on port 2 (\(USBCI.speed(usbip: h.viewer.dev.attach.speed)!))"],
              "usb ci: the next second's first port line follows a note for those left out")
        h.core.remove(200, reason: 0)
        h.core.flushLog()
        check(h.log.last?.contains("left port") == true, "usb ci: nothing left out, no note at the end")
    }

    h.core.fail("test")
    h.host.controllerChanged(USBPolicy.offer(settings: USBSettings(enabled: true), permissions: nil, controller: h.core))
    h.run()
    check(!h.core.isAvailable && !h.host.offer.isOpen && h.host.attached.isEmpty,
          "usb ci: a failed controller withdraws the offer and detaches what was attached")
}

/// Which controller an interest notification is for (VirtualUSBController's callback).
func usbInterestTests() {
    check(USBCI.interestTarget(refCon: 0x2000, registered: [0x1000, 0x2000]) == 1
          && USBCI.interestTarget(refCon: 0x3000, registered: [0x1000]) == 0
          && USBCI.interestTarget(refCon: 0, registered: [0x1000]) == 0
          && USBCI.interestTarget(refCon: 0x3000, registered: [0x1000, 0x2000]) == nil
          && USBCI.interestTarget(refCon: 0, registered: [0, 0x2000]) == nil
          && USBCI.interestTarget(refCon: 0x1000, registered: []) == nil,
          "usb ci: an interest notification fails the controller its refCon names; an unknown refCon fails the only one, or none when there are several")
}

