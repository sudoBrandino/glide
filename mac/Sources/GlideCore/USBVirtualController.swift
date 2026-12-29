import Foundation

// The virtual host controller's logic (USB_REDIRECTION.md §6, phase U2), sans-IO: what
// IOUSBHostControllerInterface's commands and doorbells mean for a device presented by
// `HostUSBDevices`. The command, port, device and endpoint rules, the doorbell → USBIP_CMD_SUBMIT
// mapping and the completions are here, behind `USBCIDriver`; glide-host's VirtualUSBController
// implements the driver with IOUSBHost's state machines, and glide-selftest with a fake that keeps
// the transfer rings in arrays. Constants follow IOUSBHostControllerInterfaceDefinitions.h (the SDK
// is authoritative; GlideHostTests compares them).
//
// What this side decides, and what is still UNCONFIRMED until a controller runs (§8 U2):
// - Control transfers: the Setup message completes at once (length 0); the data stage's Normal
//   message carries the USB/IP submit (setup packet and data); the Status message completes at
//   once after a data stage, else it carries a zero-length submit. A second Normal message in one
//   data stage is a fault. The logic completes every message; the driver passes over NoResponse
//   ones (`enqueueTransferCompletionForMessage` takes only a message that wants a response, and
//   skips the NoResponse ones before it: seen in lldb disassembly of IOUSBHost on macOS 27.4,
//   USB_REDIRECTION.md §8, U3's hardware checklist) and reports their lengths with the next one that wants a
//   response. A completion the driver refuses blocks the endpoint until a reset, SetNextTransfer
//   or doorbell: pumping on would submit a message again.
// - One transfer per endpoint on the wire at a time (control, interrupt and bulk alike).
// - Port reset, suspend, resume, disable and SET_ADDRESS stay here (usbipd-win has no reset path,
//   PROTOCOL.md §8.4); DeviceCreate assigns the address.
// - A pause normally unlinks what is on the wire. Under cancellation pressure EndpointPause
//   can keep a bulk or interrupt read for the same ring message. In either case nothing is
//   written or completed to the kernel while paused.
//   EndpointSetNextTransfer, EndpointReset and EndpointDestroy drop it.
// - usbipd-win aborts a whole endpoint, not one transfer (USB_REDIRECTION.md "Open follow-ups"):
//   unlinking on pause also unlinks what the other direction of the same endpoint number has on
//   the wire, and that transfer is submitted again when it comes back cancelled. A transfer that
//   comes back cancelled without this side asking completes with an error: the endpoint halts and
//   the kernel resets it.
// - Isochronous endpoints are refused at EndpointCreate (and devices with them before they are
//   presented, §8.5).

/// IOUSBHostCIMessage: 16 bytes, packed (control, data0, data1).
public struct USBCIMessage: Equatable, Sendable {
    public var control: UInt32
    public var data0: UInt32
    public var data1: UInt64

    public init(control: UInt32 = 0, data0: UInt32 = 0, data1: UInt64 = 0) {
        self.control = control; self.data0 = data0; self.data1 = data1
    }

    /// IOUSBHostCIMessageControlType.
    public var type: UInt8 { UInt8(control & 0x3F) }
    /// IOUSBHostCIMessageControlStatus (responses and completions).
    public var status: UInt8 { UInt8((control >> 8) & 0xF) }
    public var noResponse: Bool { control & USBCI.controlNoResponse != 0 }
    public var valid: Bool { control & USBCI.controlValid != 0 }

    /// Commands: the root port (port commands, DeviceCreate).
    public var rootPort: Int { Int(data0 & 0xF) }
    /// DeviceCreate: the route string below the root port (0 for a device on the root port).
    public var route: UInt32 { (data0 >> 4) & 0xFFFFF }
    /// Device and endpoint commands, doorbells: the device address.
    public var deviceAddress: UInt8 { UInt8(data0 & 0xFF) }
    /// Endpoint commands, doorbells: the endpoint address (direction in bit 7).
    public var endpointAddress: UInt8 { UInt8((data0 >> 8) & 0xFF) }

    /// Setup transfers: the 8-byte setup packet, as on the bus (data1 holds it little-endian).
    public var setupPacket: [UInt8] { (0..<8).map { UInt8((data1 >> (8 * UInt64($0))) & 0xFF) } }
    /// Normal and isochronous transfers: the length in bytes.
    public var transferLength: Int { Int(data0 & 0x0FFF_FFFF) }

    public static func setup(_ s: [UInt8]) -> UInt64 {
        s.prefix(8).enumerated().reduce(UInt64(0)) { $0 | UInt64($1.element) << (8 * UInt64($1.offset)) }
    }
}

/// IOUSBHostControllerInterface's constants (IOUSBHostControllerInterfaceDefinitions.h).
public enum USBCI {
    public static let controlValid: UInt32 = 1 << 15
    public static let controlNoResponse: UInt32 = 1 << 14

    // IOUSBHostCIMessageType
    public static let controllerCapabilities: UInt8 = 0x00
    public static let portCapabilities: UInt8 = 0x01
    public static let portEvent: UInt8 = 0x08
    public static let controllerPowerOn: UInt8 = 0x10
    public static let controllerPowerOff: UInt8 = 0x11
    public static let controllerStart: UInt8 = 0x12
    public static let controllerPause: UInt8 = 0x13
    public static let controllerFrameNumber: UInt8 = 0x14
    public static let portPowerOn: UInt8 = 0x18
    public static let portPowerOff: UInt8 = 0x19
    public static let portResume: UInt8 = 0x1A
    public static let portSuspend: UInt8 = 0x1B
    public static let portReset: UInt8 = 0x1C
    public static let portDisable: UInt8 = 0x1D
    public static let portStatus: UInt8 = 0x1E
    public static let deviceCreate: UInt8 = 0x20
    public static let deviceDestroy: UInt8 = 0x21
    public static let deviceStart: UInt8 = 0x22
    public static let devicePause: UInt8 = 0x23
    public static let deviceUpdate: UInt8 = 0x24
    public static let endpointCreate: UInt8 = 0x28
    public static let endpointDestroy: UInt8 = 0x29
    public static let endpointPause: UInt8 = 0x2B
    public static let endpointUpdate: UInt8 = 0x2C
    public static let endpointReset: UInt8 = 0x2D
    public static let endpointSetNextTransfer: UInt8 = 0x2E
    public static let commandMax: UInt8 = 0x37
    public static let setupTransfer: UInt8 = 0x38
    public static let normalTransfer: UInt8 = 0x39
    public static let statusTransfer: UInt8 = 0x3A
    public static let isochronousTransfer: UInt8 = 0x3B
    public static let link: UInt8 = 0x3C

    /// IOUSBHostCIMessageStatus.
    public enum Status: UInt8, Sendable {
        case success = 1, offline, notPermitted, badArgument, timeout, noResources, endpointStopped, protocolError,
             transactionError, overrunError, stallError, missedServiceError, error
    }

    /// IOUSBHostCIDeviceSpeed (tIOUSBHostConnectionSpeed: full is 1, low 2).
    public enum Speed: UInt8, Sendable { case none = 0, full = 1, low = 2, high = 3, superSpeed = 4 }

    /// IOUSBHostCILinkState.
    public enum LinkState: UInt8, Sendable { case u0 = 0, u3 = 3, disabled = 4, rxDetect = 5, reset = 9, resume = 15 }

    /// The CI speed of a USB/IP speed (`USB.speedLow` …); nil for one v1 doesn't present.
    public static func speed(usbip: UInt8) -> Speed? {
        switch usbip {
        case USB.speedLow: return .low
        case USB.speedFull: return .full
        case USB.speedHigh: return .high
        default: return nil
        }
    }

    /// A USB/IP status (0 or a negative Linux errno) as a transfer completion's status.
    /// -EREMOTEIO (a short packet) and -EXDEV (a partial isochronous transfer) are successes.
    public static func status(usbip s: Int32) -> Status {
        switch s {
        case 0, -121, -18: return .success
        case -32: return .stallError                // EPIPE
        case -75: return .overrunError              // EOVERFLOW (babble)
        case -71, -84: return .protocolError        // EPROTO, EILSEQ
        case -62, -110: return .timeout             // ETIME, ETIMEDOUT
        case -19, -108: return .offline             // ENODEV, ESHUTDOWN
        case -104, -2: return .endpointStopped      // ECONNRESET, ENOENT (unlinked)
        case -70, -63: return .transactionError     // ECOMM, ENOSR
        default: return .error
        }
    }

    /// The capabilities passed to the initializer: the controller's (port count, command timeout
    /// 2^`timeoutLog2` s, connection latency 2^`latencyLog2` ms), then one per port (USB-A, 900 mA).
    public static func capabilities(ports: Int, timeoutLog2: UInt32 = 2, latencyLog2: UInt32 = 3) -> [USBCIMessage] {
        var out = [USBCIMessage(control: UInt32(controllerCapabilities) | controlNoResponse | controlValid | UInt32(ports & 0xF) << 16,
                                data0: (timeoutLog2 & 3) | (latencyLog2 & 0xF) << 4)]
        for p in 1...ports {
            out.append(USBCIMessage(control: UInt32(portCapabilities) | controlNoResponse | controlValid | UInt32(p & 0xF) << 16,
                                    data0: 900 / 8))
        }
        return out
    }

    /// Whether a USB/IP status says the transfer was cancelled (unlinked or aborted).
    public static func cancelled(_ s: Int32) -> Bool { s == USBIP.econnreset || s == -2 }

    /// Which registered controller an interest notification is for: the one whose interface
    /// object is `refCon`; else, if only one is registered, that one (a notification with an
    /// unexpected refCon must not leave a dead controller in use); else none (logged).
    public static func interestTarget(refCon: UInt, registered: [UInt]) -> Int? {
        if let i = registered.firstIndex(of: refCon), refCon != 0 { return i }
        return registered.count == 1 ? 0 : nil
    }
}

/// An endpoint, as commands and doorbells name it.
public struct USBCIEndpointRef: Hashable, Sendable, CustomStringConvertible {
    public var device: UInt8
    public var endpoint: UInt8
    public init(device: UInt8, endpoint: UInt8) { self.device = device; self.endpoint = endpoint }
    public init(_ m: USBCIMessage) { device = m.deviceAddress; endpoint = m.endpointAddress }
    public init(doorbell d: UInt32) { device = UInt8(d & 0xFF); endpoint = UInt8((d >> 8) & 0xFF) }
    public var description: String { String(format: "%d/0x%02x", device, endpoint) }
}

/// What the controller logic needs from IOUSBHostControllerInterface and its state machines. Each
/// command is inspected and answered by the state machine that owns it (controller, port, device or
/// endpoint); the driver finds it from the command. Everything runs on one serial queue.
public protocol USBCIDriver: AnyObject {
    /// The owning state machine accepts the command in its current state.
    func inspect(_ command: USBCIMessage) -> Bool
    /// Answer the command through its state machine (which advances on success).
    func respond(_ command: USBCIMessage, status: USBCI.Status)
    /// ControllerFrameNumber: answer with the current frame and its timestamp.
    func respondFrame(_ command: USBCIMessage, status: USBCI.Status)
    /// A command no state machine owns (a bad port, a device or endpoint that couldn't be made):
    /// a raw response, so the kernel isn't left waiting.
    func respondUnowned(_ command: USBCIMessage, status: USBCI.Status)
    /// DeviceCreate: make the device's state machine. False: it couldn't be made.
    func createDevice(_ command: USBCIMessage) -> Bool
    /// DeviceCreate's answer, with the address assigned.
    func respondDeviceCreate(_ command: USBCIMessage, status: USBCI.Status, address: UInt8)
    func destroyDevice(_ address: UInt8)
    /// EndpointCreate: make the endpoint's state machine. False: it couldn't be made.
    func createEndpoint(_ command: USBCIMessage) -> Bool
    func destroyEndpoint(_ ep: USBCIEndpointRef)
    /// The endpoint descriptor(s) an EndpointCreate or EndpointUpdate points to (data1).
    func descriptor(_ command: USBCIMessage) -> [UInt8]

    func setPortPowered(_ port: Int, _ on: Bool)
    /// A device appears on (or leaves) the port: a PortEvent for the kernel.
    func setPortConnected(_ port: Int, _ on: Bool)
    func updateLink(_ port: Int, state: USBCI.LinkState, speed: USBCI.Speed)

    /// The doorbell for the endpoint. True if its state machine took it.
    func processDoorbell(_ ep: USBCIEndpointRef, _ doorbell: UInt32) -> Bool
    /// The endpoint's current transfer message if it is active and has a valid one: an identity
    /// (its address) and its contents.
    func currentTransfer(_ ep: USBCIEndpointRef) -> (id: UInt64, message: USBCIMessage)?
    /// OUT data of a Normal message (`count` ≤ its length).
    func readBuffer(_ message: USBCIMessage, count: Int) -> Data
    /// IN data into a Normal message's buffer (at most its length).
    func writeBuffer(_ message: USBCIMessage, _ data: Data)
    /// Complete the current transfer message. False if the state machine refused (not current,
    /// not active).
    func completeCurrent(_ ep: USBCIEndpointRef, status: USBCI.Status, length: Int) -> Bool

    /// Periodic frame updates while the controller is active.
    func frameUpdates(_ on: Bool)
}

/// The controller's logic: `USBControllerBackend` for `HostUSBDevices`, driven by the kernel's
/// commands and doorbells through `USBCIDriver`.
public final class USBVirtualHostController: USBControllerBackend {
    public static let portCount = 8

    public enum EndpointKind: Equatable, Sendable { case control, isochronous, bulk, interrupt }

    /// Not retained: the driver owns this controller.
    public unowned let driver: USBCIDriver
    /// The session's device channels: where submits and aborts go.
    public weak var devices: HostUSBDevices?
    /// After this side queued USB/IP work (a submit or an unlink): the session pumps and writes.
    public var onWork: (() -> Void)?
    public var log: (String) -> Void = { _ in }
    /// The clock the port lines' limit counts by (seconds; tests set it).
    public var now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    /// A device on or off a port, and its address: a viewer can attach and detach as fast as it
    /// likes, so these lines are capped at `LineLimiter.perSecond` a second.
    private var portLines = LineLimiter(noun: "USB port line")

    /// Why the controller stopped working (an exception from the kernel), nil while it works.
    public private(set) var failure: String?
    public var isAvailable: Bool { failure == nil }
    public let speeds = USB.speedsV1
    public var maxDevices: Int { Self.portCount }

    struct Port {
        var powered = false
        var connected = false
        var device: UInt32?
        var speed: USBCI.Speed = .none
    }

    final class Device {
        let address: UInt8
        let port: Int
        /// The Glide device on the port when it was created; nil once it left.
        var glide: UInt32?
        var paused = false
        init(address: UInt8, port: Int, glide: UInt32?) { self.address = address; self.port = port; self.glide = glide }
    }

    enum Stage: Equatable { case data, status, normal }

    struct InFlight {
        var transfer: UInt64
        /// The ring slot and its contents. The kernel can reuse the slot for another buffer.
        var ring: (id: UInt64, message: USBCIMessage)
        var stage: Stage
        var request: USBTransfer
        /// Its endpoint was paused: HostUSBDevices completed it at once (cancelled), and the
        /// message goes again when the endpoint resumes.
        var aborted = false
        /// Dropped (reset, next transfer, destroy): its result goes nowhere.
        var discard = false
        /// This side unlinked it because the other direction of its endpoint number was paused
        /// (usbipd-win aborts the whole endpoint): its real result still comes back (an OUT the
        /// device already took completes, never written twice); only a cancellation sends it again.
        var sibling = false
    }

    final class Endpoint {
        let ref: USBCIEndpointRef
        var kind: EndpointKind
        var interval: UInt32
        var inFlight: InFlight?
        /// Control endpoints: the setup packet of the transfer in progress, and whether its data
        /// stage ran.
        var setup: [UInt8]?
        var dataDone = false
        /// The driver refused a completion: nothing more is done on this endpoint until a reset,
        /// SetNextTransfer or doorbell (pumping again would resubmit a message already sent).
        var blocked = false
        /// EndpointPause or DevicePause: nothing is submitted until a doorbell (or DeviceStart)
        /// resumes it, so the paused message isn't sent again from inside the pause.
        var paused = false
        init(ref: USBCIEndpointRef, kind: EndpointKind, interval: UInt32) { self.ref = ref; self.kind = kind; self.interval = interval }
        var number: UInt8 { ref.endpoint & 0x0F }
        var isIn: Bool { ref.endpoint & 0x80 != 0 }
    }

    private(set) var ports = [Port](repeating: Port(), count: USBVirtualHostController.portCount)
    private var addresses: [UInt8: Device] = [:]
    private var endpoints: [USBCIEndpointRef: Endpoint] = [:]
    private var transfers: [UInt64: USBCIEndpointRef] = [:]
    private var nextTransfer: UInt64 = 1
    public private(set) var active = false

    public init(driver: USBCIDriver) { self.driver = driver }

    // MARK: USBControllerBackend

    public func present(_ device: UInt32, _ info: USBPresentedDevice) -> Bool {
        guard isAvailable, let speed = USBCI.speed(usbip: info.attach.speed),
              let i = ports.firstIndex(where: { $0.device == nil }) else { return false }
        ports[i].device = device
        ports[i].speed = speed
        portLog("usb: device \(device) on port \(i + 1) (\(speed))")
        if ports[i].powered { connect(i) }
        return true
    }

    public func complete(_ device: UInt32, transfer: UInt64, status: Int32, data: Data) {
        guard let ref = transfers.removeValue(forKey: transfer), let e = endpoints[ref], let f = e.inFlight, f.transfer == transfer else { return }
        e.inFlight = nil
        if e.paused { return }  // including a read kept across EndpointPause: discard, retry on resume
        if f.discard { return pump(e) }
        if f.aborted {
            // Paused: HostUSBDevices completed the abort at once, so this is that cancellation
            // (a reply already on its way is dropped there: nothing is written after the pause).
            // The message goes again when the endpoint resumes (pump waits while it is paused).
            return pump(e)
        }
        var forced: USBCI.Status?
        if USBCI.cancelled(status) {
            if f.sibling, case let .pending(again) = submit(e, ring: f.ring, stage: f.stage, f.request) {
                // Unlinked here for its sibling's pause: send it again.
                e.inFlight = again
                return
            }
            // Cancelled without this side asking (or it couldn't go again): an error, so the
            // endpoint halts and the kernel resets it rather than resubmitting forever.
            if !f.sibling { log("usb: \(ref): transfer cancelled by the other side; failing it") }
            forced = .error
        }
        guard let cur = driver.currentTransfer(ref), cur.id == f.ring.id,
              !f.request.isIn || f.stage != .normal || cur.message == f.ring.message else {
            log("usb: \(ref): a result for a message that is no longer current, dropped")
            return pump(e)
        }
        finish(e, cur.message, stage: f.stage, request: f.request, status: status, data: data, forced: forced)
        pump(e)
    }

    public func remove(_ device: UInt32, reason: UInt8) {
        guard let i = ports.firstIndex(where: { $0.device == device }) else { return }
        portLog("usb: device \(device) left port \(i + 1) (reason \(reason))")
        ports[i].device = nil
        ports[i].speed = .none
        if ports[i].connected {
            ports[i].connected = false
            driver.setPortConnected(i + 1, false)
        }
        // HostUSBDevices dropped its requests: nothing more comes back for them.
        for d in addresses.values where d.port == i + 1 && d.glide == device {
            d.glide = nil
            for e in endpoints.values where e.ref.device == d.address {
                if let f = e.inFlight { transfers[f.transfer] = nil }
                e.inFlight = nil
            }
        }
    }

    /// The kernel reported a fatal problem: nothing more works; the session withdraws the offer.
    public func fail(_ why: String) {
        guard failure == nil else { return }
        failure = why
        log("usb: controller failed: \(why)")
        active = false
        driver.frameUpdates(false)
    }

    // MARK: commands

    public func handle(command c: USBCIMessage) {
        let t = c.type
        switch t {
        case USBCI.controllerPowerOn ... USBCI.controllerPause:
            guard driver.inspect(c) else { return driver.respond(c, status: .error) }
            switch t {
            case USBCI.controllerStart: active = true; driver.frameUpdates(true)
            case USBCI.controllerPause, USBCI.controllerPowerOff: active = false; driver.frameUpdates(false)
            default: break
            }
            driver.respond(c, status: .success)
        case USBCI.controllerFrameNumber:
            driver.respondFrame(c, status: driver.inspect(c) ? .success : .error)
        case USBCI.portPowerOn ... USBCI.portStatus:
            portCommand(c)
        case USBCI.deviceCreate:
            deviceCreate(c)
        case USBCI.deviceDestroy ... USBCI.deviceUpdate:
            deviceCommand(c)
        case USBCI.endpointCreate:
            endpointCreate(c)
        case USBCI.endpointDestroy ... USBCI.endpointSetNextTransfer:
            endpointCommand(c)
        default:
            log(String(format: "usb: unknown command 0x%02x", t))
            if t >= 0x10 && t <= USBCI.commandMax { driver.respondUnowned(c, status: .badArgument) }
        }
    }

    private func portCommand(_ c: USBCIMessage) {
        let p = c.rootPort
        guard (1...Self.portCount).contains(p) else { return driver.respondUnowned(c, status: .badArgument) }
        guard driver.inspect(c) else { return driver.respond(c, status: .error) }
        let i = p - 1
        switch c.type {
        case USBCI.portPowerOn:
            ports[i].powered = true
            driver.setPortPowered(p, true)
            driver.respond(c, status: .success)
            if ports[i].device != nil { connect(i) }
            return
        case USBCI.portPowerOff:
            ports[i].powered = false
            ports[i].connected = false
            driver.setPortPowered(p, false)
        case USBCI.portReset:
            // Local (PROTOCOL.md §8.4): the device on the PC was reset when it was imported. An
            // empty port has nothing to reset: done.
            if ports[i].connected { driver.updateLink(p, state: .u0, speed: ports[i].speed) }
        case USBCI.portResume:
            if ports[i].connected { driver.updateLink(p, state: .u0, speed: ports[i].speed) }
        case USBCI.portSuspend:
            if ports[i].connected { driver.updateLink(p, state: .u3, speed: ports[i].speed) }
        case USBCI.portDisable:
            driver.updateLink(p, state: .disabled, speed: ports[i].speed)
        default:  // PortStatus: the state machine has the link state already
            break
        }
        driver.respond(c, status: .success)
    }

    private func deviceCreate(_ c: USBCIMessage) {
        let p = c.rootPort
        guard (1...Self.portCount).contains(p), c.route == 0, ports[p - 1].connected, let glide = ports[p - 1].device else {
            return driver.respondUnowned(c, status: .offline)
        }
        guard let address = (UInt8(1)...127).first(where: { addresses[$0] == nil }) else {
            return driver.respondUnowned(c, status: .noResources)
        }
        guard driver.createDevice(c) else { return driver.respondUnowned(c, status: .error) }
        addresses[address] = Device(address: address, port: p, glide: glide)
        portLog("usb: device \(glide) has address \(address)")
        driver.respondDeviceCreate(c, status: .success, address: address)
    }

    private func deviceCommand(_ c: USBCIMessage) {
        let a = c.deviceAddress
        guard let d = addresses[a] else { return driver.respondUnowned(c, status: .badArgument) }
        guard driver.inspect(c) else { return driver.respond(c, status: .error) }
        let eps = endpoints.values.filter { $0.ref.device == a }
        switch c.type {
        case USBCI.deviceDestroy:
            for e in eps { drop(e); endpoints[e.ref] = nil; driver.destroyEndpoint(e.ref) }
            addresses[a] = nil
            driver.respond(c, status: .success)
            driver.destroyDevice(a)
            return
        case USBCI.devicePause:
            d.paused = true
            for e in eps { pause(e) }
        case USBCI.deviceStart:
            d.paused = false
            driver.respond(c, status: .success)
            for e in eps { resume(e) }
            return
        default: break  // DeviceUpdate: nothing in the controller depends on it
        }
        driver.respond(c, status: .success)
    }

    private func endpointCreate(_ c: USBCIMessage) {
        let ref = USBCIEndpointRef(c)
        guard addresses[ref.device] != nil, endpoints[ref] == nil else { return driver.respondUnowned(c, status: .badArgument) }
        guard driver.createEndpoint(c) else { return driver.respondUnowned(c, status: .error) }
        guard let info = Self.endpointInfo(ref.endpoint, driver.descriptor(c)), info.kind != .isochronous else {
            log("usb: \(ref): refused (no endpoint descriptor, or isochronous)")
            driver.respond(c, status: .badArgument)
            return driver.destroyEndpoint(ref)
        }
        endpoints[ref] = Endpoint(ref: ref, kind: info.kind, interval: info.interval)
        driver.respond(c, status: .success)
    }

    private func endpointCommand(_ c: USBCIMessage) {
        let ref = USBCIEndpointRef(c)
        guard let e = endpoints[ref] else { return driver.respondUnowned(c, status: .badArgument) }
        guard driver.inspect(c) else { return driver.respond(c, status: .error) }
        switch c.type {
        case USBCI.endpointDestroy:
            drop(e)
            endpoints[ref] = nil
            driver.respond(c, status: .success)
            driver.destroyEndpoint(ref)
            return
        case USBCI.endpointPause:
            pause(e, allowIdleRead: true)
        case USBCI.endpointUpdate:
            if e.paused { pause(e) }  // a kept read cannot cross an endpoint change
            if let info = Self.endpointInfo(ref.endpoint, driver.descriptor(c)) { e.kind = info.kind; e.interval = info.interval }
        case USBCI.endpointReset, USBCI.endpointSetNextTransfer:
            drop(e)
        default: break
        }
        driver.respond(c, status: .success)
    }

    /// The endpoint's type and interval from its descriptor (an endpoint descriptor, or a synthetic
    /// configuration descriptor that contains one). Endpoint 0 is control without one.
    public static func endpointInfo(_ address: UInt8, _ desc: [UInt8]) -> (kind: EndpointKind, interval: UInt32)? {
        var p = 0
        while p + 2 <= desc.count {
            let len = Int(desc[p])
            guard len >= 2, p + len <= desc.count else { break }
            if desc[p + 1] == 5, len >= 7, desc[p + 2] == address {
                let kind: EndpointKind = [.control, .isochronous, .bulk, .interrupt][Int(desc[p + 3] & 3)]
                return (kind, UInt32(max(1, desc[p + 6])))
            }
            // A configuration container: step into it (its own 9 bytes, then the rest).
            p += len
        }
        return address & 0x7F == 0 ? (.control, 0) : nil
    }

    // MARK: doorbells and transfers

    /// Doorbells from the kernel, in order.
    public func doorbells(_ values: [UInt32]) {
        for v in values {
            let ref = USBCIEndpointRef(doorbell: v)
            guard let e = endpoints[ref] else { log("usb: doorbell for unknown endpoint \(ref)"); continue }
            guard driver.processDoorbell(ref, v) else { continue }
            e.blocked = false
            resume(e)
        }
    }

    enum SubmitOutcome { case pending(InFlight), done(Int32, Data), refused(String) }

    /// Work through the endpoint's ring until a transfer has to wait for the device.
    func pump(_ e: Endpoint) {
        guard e.inFlight == nil, !e.blocked, !e.paused, endpoints[e.ref] === e, let d = addresses[e.ref.device], !d.paused else { return }
        for _ in 0..<1024 {
            guard let cur = driver.currentTransfer(e.ref) else { return }
            let m = cur.message
            guard d.glide != nil else {
                // The device left: fail fast until the kernel tears the endpoint down.
                _ = completeCurrent(e, status: .offline, length: 0)
                return
            }
            let stage: Stage, request: USBTransfer
            switch m.type {
            case USBCI.setupTransfer:
                guard e.kind == .control else { return fault(e, "a setup message on a \(e.kind) endpoint") }
                e.setup = m.setupPacket
                e.dataDone = false
                guard completeCurrent(e, status: .success, length: 0) else { return }
                continue
            case USBCI.normalTransfer where e.kind == .control:
                guard let s = e.setup else { return fault(e, "a data stage without a setup message") }
                guard !e.dataDone else { return fault(e, "a second data stage message") }
                let isIn = s[0] & 0x80 != 0
                let wLength = Int(s[6]) | Int(s[7]) << 8
                let n = min(m.transferLength, wLength)
                stage = .data
                request = USBTransfer(endpoint: 0, isIn: isIn, kind: .control, setup: s, length: UInt32(n),
                                      data: isIn ? Data() : driver.readBuffer(m, count: n))
            case USBCI.normalTransfer:
                guard e.kind == .bulk || e.kind == .interrupt else { return fault(e, "a normal message on a \(e.kind) endpoint") }
                let n = m.transferLength
                stage = .normal
                request = USBTransfer(endpoint: e.number, isIn: e.isIn, kind: e.kind == .interrupt ? .interrupt(interval: e.interval) : .bulk,
                                      length: UInt32(clamping: n), data: e.isIn ? Data() : driver.readBuffer(m, count: n))
            case USBCI.statusTransfer:
                guard e.kind == .control, let s = e.setup else { return fault(e, "a status message without a setup message") }
                if e.dataDone {
                    e.setup = nil
                    guard completeCurrent(e, status: .success, length: 0) else { return }
                    continue
                }
                stage = .status
                request = USBTransfer(endpoint: 0, isIn: false, kind: .control, setup: s)
            default:
                // Isochronous transfers aren't carried (a device with them is refused before it is
                // presented); the state machine follows links itself.
                return fault(e, String(format: "message type 0x%02x", m.type))
            }
            switch submit(e, ring: cur, stage: stage, request) {
            case let .pending(f):
                e.inFlight = f
                return
            case let .done(status, data):
                finish(e, m, stage: stage, request: request, status: status, data: data)
            case let .refused(why):
                return fault(e, why)
            }
        }
    }

    private func submit(_ e: Endpoint, ring: (id: UInt64, message: USBCIMessage), stage: Stage, _ t: USBTransfer) -> SubmitOutcome {
        guard let devs = devices, let glide = addresses[e.ref.device]?.glide else { return .refused("the device is gone") }
        let id = nextTransfer
        nextTransfer += 1
        switch devs.submit(glide, transfer: id, t) {
        case .queued:
            transfers[id] = e.ref
            onWork?()
            return .pending(InFlight(transfer: id, ring: ring, stage: stage, request: t))
        case .local:
            return .done(0, Data())  // SET_ADDRESS (§8.4)
        case let .refused(why):
            return .refused(why)
        }
    }

    /// A USB/IP result for the endpoint's current message (`forced`: its completion status instead).
    private func finish(_ e: Endpoint, _ m: USBCIMessage, stage: Stage, request: USBTransfer, status: Int32, data: Data,
                        forced: USBCI.Status? = nil) {
        let st = forced ?? USBCI.status(usbip: status)
        var length = 0
        if request.isIn {
            let d = data.prefix(Int(request.length))
            if !d.isEmpty { driver.writeBuffer(m, d) }
            length = d.count
        } else if st == .success {
            length = Int(request.length)
        }
        switch stage {
        case .data: e.dataDone = true
        case .status: e.setup = nil; length = 0
        case .normal: break
        }
        if st != .success { e.setup = nil }
        _ = completeCurrent(e, status: st, length: length)
    }

    /// Complete the endpoint's current message; if the driver refuses, block the endpoint.
    private func completeCurrent(_ e: Endpoint, status: USBCI.Status, length: Int) -> Bool {
        if driver.completeCurrent(e.ref, status: status, length: length) { return true }
        if !e.blocked { log("usb: \(e.ref): a completion was refused; the endpoint waits for a reset or a doorbell") }
        e.blocked = true
        return false
    }

    /// Something this side can't carry: fail the message (the endpoint halts; the kernel resets it).
    private func fault(_ e: Endpoint, _ why: String) {
        log("usb: \(e.ref): \(why)")
        e.setup = nil
        _ = completeCurrent(e, status: .error, length: 0)
    }

    /// A kept read belongs only to the original ring message. If it changed, or its reply
    /// started during the pause, take the usual abort path before pumping the ring.
    private func resume(_ e: Endpoint) {
        if e.paused, let f = e.inFlight, !f.aborted, !f.discard {
            if let cur = driver.currentTransfer(e.ref), cur == f.ring,
               let glide = addresses[e.ref.device]?.glide,
               devices?.canKeepRead(glide, transfer: f.transfer, resuming: true) == true {
                e.paused = false
                return
            }
            pause(e)
        }
        e.paused = false
        pump(e)
    }

    /// EndpointPause / DevicePause: the endpoint waits for its resume. Normally the transfer is
    /// unlinked and completed at once on this side (cancelled), its message kept for the resume,
    /// and nothing is completed to the kernel. usbipd-win aborts the whole endpoint number, so
    /// the other direction's transfer is unlinked too, but it keeps its real result: an OUT the
    /// device already took completes as done (never written twice), a cancelled one goes again.
    private func pause(_ e: Endpoint, allowIdleRead: Bool = false) {
        e.paused = true
        guard var f = e.inFlight, !f.aborted, !f.discard else { return }
        // A timeout followed by a doorbell for the same idle read can repeat indefinitely.
        // Keep one real submit at the limit so input can still arrive and confirm the aborts.
        if allowIdleRead, f.stage == .normal, e.number != 0, e.isIn, !f.sibling,
           let glide = addresses[e.ref.device]?.glide,
           devices?.canKeepRead(glide, transfer: f.transfer, resuming: false) == true { return }
        f.aborted = true
        e.inFlight = f
        abort(e, f, now: true)
        for o in endpoints.values where o !== e && o.ref.device == e.ref.device && o.number == e.number && o.number != 0 {
            guard var g = o.inFlight, !g.aborted, !g.discard, !g.sibling else { continue }
            g.sibling = true
            o.inFlight = g
            abort(o, g, now: false)
        }
    }

    /// EndpointReset, SetNextTransfer, Destroy: forget the endpoint's transfer and state. The
    /// endpoint counts as paused from here (a doorbell resumes it after a reset or SetNextTransfer),
    /// so the abort's completion can't submit its message again from inside the command: an
    /// endpoint destroyed while still Active would otherwise send it once more and orphan it.
    private func drop(_ e: Endpoint) {
        if e.paused { pause(e) }  // a kept read now needs a real abort, including its sibling
        e.paused = true
        e.setup = nil
        e.dataDone = false
        e.blocked = false
        guard var f = e.inFlight else { return }
        let wasAborted = f.aborted
        f.discard = true
        e.inFlight = f
        if !wasAborted { abort(e, f, now: true) }
    }

    /// `now`: complete it at once on this side (the kernel paused or dropped its endpoint);
    /// otherwise only unlink it and wait for its real result (a sibling, `InFlight.sibling`).
    private func abort(_ e: Endpoint, _ f: InFlight, now: Bool) {
        guard let glide = addresses[e.ref.device]?.glide else { return }
        devices?.abort(glide, transfer: f.transfer, completeNow: now)
        onWork?()
    }

    private func portLog(_ line: String) {
        for l in portLines.admit([line], now: now()) { log(l) }
    }

    /// Says what the port lines' limit left out, if anything (the controller stops).
    public func flushLog() {
        for l in portLines.flush() { log(l) }
    }

    private func connect(_ i: Int) {
        guard !ports[i].connected, ports[i].device != nil else { return }
        ports[i].connected = true
        driver.setPortConnected(i + 1, true)
    }

    // MARK: inspection (tests, logs)

    public func port(of device: UInt32) -> Int? { ports.firstIndex { $0.device == device }.map { $0 + 1 } }
    public func isConnected(port: Int) -> Bool { ports[port - 1].connected }
    public func address(of device: UInt32) -> UInt8? { addresses.values.first { $0.glide == device }?.address }
    public func hasEndpoint(_ ref: USBCIEndpointRef) -> Bool { endpoints[ref] != nil }
    public func inFlight(_ ref: USBCIEndpointRef) -> Bool { endpoints[ref]?.inFlight != nil }
}

/// The controller's 1 ms frame clock, from mach_absolute_time ticks. A frame is reported once:
/// `IOUSBHostCIControllerStateMachine.enqueueUpdatedFrame` rejects a repeat and a frame duration
/// off by more than 1% (the timestamp is the start of the frame, so it is exact).
public struct USBFrameClock: Sendable {
    public let origin: UInt64
    public let ticksPerMs: UInt64
    public private(set) var last: UInt64?

    public init(origin: UInt64, ticksPerMs: UInt64) { self.origin = origin; self.ticksPerMs = max(1, ticksPerMs) }

    /// The frame `now` falls in and the tick its start falls on; nil if that frame was reported.
    public mutating func next(_ now: UInt64) -> (frame: UInt64, timestamp: UInt64)? {
        let f = (now &- origin) / ticksPerMs
        if let l = last, f <= l { return nil }
        last = f
        return (f, origin + f * ticksPerMs)
    }

    /// Ticks until the next frame starts.
    public func untilNext(_ now: UInt64) -> UInt64 { ticksPerMs - (now &- origin) % ticksPerMs }
}
