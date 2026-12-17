import Foundation
import GlideCore
import IOUSBHost
import Security

// The virtual USB host controller (USB_REDIRECTION.md §6, phase U2): IOUSBHostControllerInterface
// with 8 ports, driving GlideCore's USBVirtualHostController (the command, port, device and
// endpoint logic) through USBCIDriver. It needs the managed entitlement
// com.apple.developer.usb.host-controller-interface: without it the interface can't be created
// (IOUSBHostErrorDomain, kIOReturnNotOpen "Unable to connect to the kernel" on macOS 27), and
// `start` reports the controller unavailable, so the host never sends UsbCaps.
//
// Everything runs on the session's queue: the interface's command and doorbell handlers are
// given it, and the session calls the controller only there.

/// Why there is (or isn't) a controller: Settings shows it, the session logs it.
enum USBControllerStatus: Equatable {
    /// This build's signature lacks the entitlement (every build until Apple grants it).
    case notEntitled
    /// The entitlement is there but the interface didn't come up.
    case failed(String)
    /// The last controller started (or none was tried yet with the entitlement).
    case ready

    var summary: String {
        switch self {
        case .notEntitled: return "needs Apple's approval: this build of Glide can't present USB devices yet"
        case let .failed(why): return "the virtual USB controller didn't start: \(why)"
        case .ready: return "ready"
        }
    }
}

final class VirtualUSBController: USBCIDriver {
    static let entitlement = "com.apple.developer.usb.host-controller-interface"

    /// The running process's signature claims the entitlement (SecTask; read once).
    static let entitled: Bool = {
        guard let task = SecTaskCreateFromSelf(nil),
              let v = SecTaskCopyValueForEntitlement(task, entitlement as CFString, nil) else { return false }
        return (v as? Bool) ?? ((v as? NSNumber)?.boolValue ?? false)
    }()

    private static let statusLock = NSLock()
    private static var lastFailure: String?

    /// For Settings and the log.
    static var status: USBControllerStatus {
        guard entitled else { return .notEntitled }
        statusLock.lock(); defer { statusLock.unlock() }
        return lastFailure.map(USBControllerStatus.failed) ?? .ready
    }

    private(set) var core: USBVirtualHostController!
    private let queue: DispatchQueue
    private var iface: IOUSBHostControllerInterface?
    private var deviceMachines: [UInt8: IOUSBHostCIDeviceStateMachine] = [:]
    private var endpointMachines: [USBCIEndpointRef: IOUSBHostCIEndpointStateMachine] = [:]
    private var frameTimer: DispatchSourceTimer?
    private var clock: USBFrameClock
    private let logLine: (String) -> Void

    /// A controller on `queue` (the session's), or why there is none.
    static func start(queue: DispatchQueue, log: @escaping (String) -> Void) -> Result<VirtualUSBController, USBControllerError> {
        guard entitled else { return .failure(.notEntitled) }
        let c = VirtualUSBController(queue: queue, log: log)
        do {
            try c.open()
        } catch {
            statusLock.lock(); lastFailure = "\(error)"; statusLock.unlock()
            return .failure(error)
        }
        statusLock.lock(); lastFailure = nil; statusLock.unlock()
        return .success(c)
    }

    private init(queue: DispatchQueue, log: @escaping (String) -> Void) {
        self.queue = queue
        self.logLine = log
        var tb = mach_timebase_info_data_t()
        mach_timebase_info(&tb)
        // Ticks per millisecond: 1e6 ns * denom / numer.
        clock = USBFrameClock(origin: mach_absolute_time(), ticksPerMs: UInt64(1_000_000) * UInt64(tb.denom) / UInt64(max(1, tb.numer)))
        core = USBVirtualHostController(driver: self)
        core.log = log
    }

    private func open() throws(USBControllerError) {
        let caps = USBCI.capabilities(ports: USBVirtualHostController.portCount)
        let data = caps.map(Self.raw).withUnsafeBytes { Data($0) }
        var error: NSError?
        let made = IOUSBHostControllerInterface(
            __capabilities: data, queue: queue, interruptRateHz: 0, error: &error,
            commandHandler: { [weak self] _, command in self?.core.handle(command: Self.glide(command)) },
            doorbellHandler: { [weak self] _, bells, count in
                guard let self else { return }
                self.core.doorbells(Array(UnsafeBufferPointer(start: bells, count: Int(count))))
            },
            interestHandler: VirtualUSBController.interest)
        guard let made else {
            let e = error.map { String(format: "%@ (0x%08x)", $0.localizedDescription, UInt32(bitPattern: Int32(truncatingIfNeeded: $0.code))) }
            throw .createFailed(e ?? "no controller")
        }
        iface = made
        Self.register(self, made)
        logLine("usb: virtual controller \(made.uuid.uuidString) up, \(USBVirtualHostController.portCount) ports")
    }

    /// Ends the controller (the session ended): ports go away with it.
    func stop() {
        core.flushLog()
        frameUpdates(false)
        if let i = iface { Self.unregister(i); i.destroy() }
        iface = nil
        deviceMachines.removeAll()
        endpointMachines.removeAll()
    }

    deinit { if let i = iface { Self.unregister(i); i.destroy() } }

    // MARK: messages

    private static func raw(_ m: USBCIMessage) -> IOUSBHostCIMessage { IOUSBHostCIMessage(control: m.control, data0: m.data0, data1: m.data1) }
    private static func glide(_ m: IOUSBHostCIMessage) -> USBCIMessage { USBCIMessage(control: m.control, data0: m.data0, data1: m.data1) }
    private static func ciStatus(_ s: USBCI.Status) -> IOUSBHostCIMessageStatus { IOUSBHostCIMessageStatus(rawValue: UInt32(s.rawValue)) }

    private func failed(_ what: String, _ e: NSError?) {
        logLine("usb: \(what) failed\(e.map { ": \($0.localizedDescription)" } ?? "")")
    }

    // MARK: USBCIDriver: commands

    private func portMachine(_ c: USBCIMessage) -> IOUSBHostCIPortStateMachine? {
        guard let i = iface else { return nil }
        var raw = Self.raw(c)
        var e: NSError?
        let p = i.getPortStateMachine(forCommand: &raw, error: &e)
        return e == nil ? p : nil
    }

    func inspect(_ c: USBCIMessage) -> Bool {
        var raw = Self.raw(c)
        do {
            switch c.type {
            case USBCI.controllerPowerOn ... USBCI.controllerFrameNumber:
                guard let i = iface else { return false }
                try i.controllerStateMachine.inspectCommand(&raw)
            case USBCI.portPowerOn ... USBCI.portStatus:
                guard let p = portMachine(c) else { return false }
                try p.inspectCommand(&raw)
            case USBCI.deviceCreate ... USBCI.deviceUpdate:
                guard let d = deviceMachines[c.deviceAddress] else { return false }
                try d.inspectCommand(&raw)
            default:
                guard let e = endpointMachines[USBCIEndpointRef(c)] else { return false }
                try e.inspectCommand(&raw)
            }
            return true
        } catch {
            logLine("usb: command \(String(format: "0x%02x", c.type)) refused by its state machine: \(error.localizedDescription)")
            return false
        }
    }

    func respond(_ c: USBCIMessage, status: USBCI.Status) {
        var raw = Self.raw(c)
        let st = Self.ciStatus(status)
        do {
            switch c.type {
            case USBCI.controllerPowerOn ... USBCI.controllerFrameNumber:
                guard let i = iface else { return }
                try i.controllerStateMachine.respond(toCommand: &raw, status: st)
            case USBCI.portPowerOn ... USBCI.portStatus:
                guard let p = portMachine(c) else { return respondUnowned(c, status: status) }
                try p.respond(toCommand: &raw, status: st)
            case USBCI.deviceCreate ... USBCI.deviceUpdate:
                guard let d = deviceMachines[c.deviceAddress] else { return respondUnowned(c, status: status) }
                try d.respond(toCommand: &raw, status: st)
            default:
                let ref = USBCIEndpointRef(c)
                guard let e = endpointMachines[ref] else { return respondUnowned(c, status: status) }
                try e.respond(toCommand: &raw, status: st)
                // The ring moved on (or starts over): passed-over NoResponse messages no longer
                // count. Only once the command succeeded: an error leaves the ring where it was.
                if status == .success && (c.type == USBCI.endpointReset || c.type == USBCI.endpointSetNextTransfer) { cursors[ref] = nil }
            }
        } catch {
            failed(String(format: "response to command 0x%02x", c.type), error as NSError)
        }
    }

    func respondFrame(_ c: USBCIMessage, status: USBCI.Status) {
        guard let i = iface else { return }
        var raw = Self.raw(c)
        let (frame, ts) = currentFrame(waiting: true)
        do { try i.controllerStateMachine.respond(toCommand: &raw, status: Self.ciStatus(status), frame: frame, timestamp: ts) }
        catch { failed("frame number response", error as NSError) }
    }

    func respondUnowned(_ c: USBCIMessage, status: USBCI.Status) {
        guard let i = iface else { return }
        var m = Self.raw(c)
        m.control = (c.control & 0x3F) | UInt32(status.rawValue) << 8 | USBCI.controlValid
        do { try i.enqueueInterrupt(&m, expedite: true) } catch { failed("raw command response", error as NSError) }
    }

    func createDevice(_ c: USBCIMessage) -> Bool {
        guard let i = iface else { return false }
        var raw = Self.raw(c)
        do {
            let d = try IOUSBHostCIDeviceStateMachine(__interface: i, command: &raw)
            pendingDevice = d
            return true
        } catch {
            failed("device state machine", error as NSError)
            return false
        }
    }

    /// The machine DeviceCreate made, until its address is known.
    private var pendingDevice: IOUSBHostCIDeviceStateMachine?

    func respondDeviceCreate(_ c: USBCIMessage, status: USBCI.Status, address: UInt8) {
        guard let d = pendingDevice else { return respondUnowned(c, status: .error) }
        pendingDevice = nil
        deviceMachines[address] = d
        var raw = Self.raw(c)
        do { try d.respond(toCommand: &raw, status: Self.ciStatus(status), deviceAddress: Int(address)) }
        catch { failed("DeviceCreate response", error as NSError) }
    }

    func destroyDevice(_ address: UInt8) { deviceMachines[address] = nil }

    func createEndpoint(_ c: USBCIMessage) -> Bool {
        guard let i = iface else { return false }
        var raw = Self.raw(c)
        do {
            endpointMachines[USBCIEndpointRef(c)] = try IOUSBHostCIEndpointStateMachine(__interface: i, command: &raw)
            return true
        } catch {
            failed("endpoint state machine", error as NSError)
            return false
        }
    }

    func destroyEndpoint(_ ep: USBCIEndpointRef) { endpointMachines[ep] = nil; cursors[ep] = nil }

    /// The descriptor the kernel's pointer names (data1): an endpoint descriptor, or a synthetic
    /// configuration descriptor holding it (at most 4 KiB read).
    func descriptor(_ c: USBCIMessage) -> [UInt8] {
        guard let p = UnsafeRawPointer(bitPattern: UInt(c.data1)) else { return [] }
        let head = p.assumingMemoryBound(to: UInt8.self)
        let len = Int(head[0]), type = head[1]
        let n = type == 2 ? min(4096, Int(head[2]) | Int(head[3]) << 8) : len
        guard n >= 2 else { return [] }
        return Array(UnsafeBufferPointer(start: head, count: n))
    }

    // MARK: ports

    private func port(_ n: Int) -> IOUSBHostCIPortStateMachine? {
        var e: NSError?
        let p = iface?.getPortStateMachine(forPort: n, error: &e)
        return e == nil ? p : nil
    }

    func setPortPowered(_ n: Int, _ on: Bool) { port(n)?.powered = on }

    func setPortConnected(_ n: Int, _ on: Bool) { port(n)?.connected = on }

    func updateLink(_ n: Int, state: USBCI.LinkState, speed: USBCI.Speed) {
        guard let p = port(n) else { return }
        do {
            try p.updateLinkState(IOUSBHostCILinkState(rawValue: UInt32(state.rawValue)),
                                  speed: IOUSBHostCIDeviceSpeed(rawValue: UInt32(speed.rawValue)), inhibitLinkStateChange: false)
        } catch { failed("link state update on port \(n)", error as NSError) }
    }

    // MARK: transfers

    func processDoorbell(_ ep: USBCIEndpointRef, _ doorbell: UInt32) -> Bool {
        guard let e = endpointMachines[ep] else { return false }
        do { try e.processDoorbell(doorbell); return true } catch {
            failed("doorbell for \(ep)", error as NSError)
            return false
        }
    }

    /// Per endpoint, the message after the NoResponse ones this side passed over: the state
    /// machine's `currentTransferMessage` stays on the first of them until a message that wants a
    /// response is completed (`enqueueTransferCompletion` skips them itself, and refuses any other
    /// message). With the bytes those messages moved, reported with that completion.
    private var cursors: [USBCIEndpointRef: (message: UnsafePointer<IOUSBHostCIMessage>, length: Int)] = [:]

    /// The ring message at `p`, following Link messages (their data1 is the next message's
    /// address); nil for a null pointer or a link loop.
    private static func resolve(_ start: UnsafePointer<IOUSBHostCIMessage>?) -> UnsafePointer<IOUSBHostCIMessage>? {
        var p = start
        for _ in 0..<64 {
            guard let q = p else { return nil }
            let m = q.pointee
            guard m.control & USBCI.controlValid != 0, UInt8(m.control & 0x3F) == USBCI.link else { return q }
            p = UnsafePointer(bitPattern: UInt(m.data1))
        }
        return nil
    }

    private func current(_ ep: USBCIEndpointRef) -> UnsafePointer<IOUSBHostCIMessage>? {
        guard let e = endpointMachines[ep], e.endpointState == IOUSBHostCIEndpointStateActive else { return nil }
        if let c = cursors[ep] { return Self.resolve(c.message) }
        // Imported as non-optional (NS_ASSUME_NONNULL) but NULL when the endpoint has no ring: go
        // through the address, so the nil check can't be optimised away.
        return Self.resolve(UnsafePointer(bitPattern: UInt(bitPattern: e.currentTransferMessage)))
    }

    func currentTransfer(_ ep: USBCIEndpointRef) -> (id: UInt64, message: USBCIMessage)? {
        guard let p = current(ep) else { return nil }
        let m = p.pointee
        guard m.control & USBCI.controlValid != 0 else { return nil }
        return (UInt64(UInt(bitPattern: p)), Self.glide(m))
    }

    func readBuffer(_ m: USBCIMessage, count: Int) -> Data {
        let n = min(count, m.transferLength)
        guard n > 0, let p = UnsafeRawPointer(bitPattern: UInt(m.data1)) else { return Data() }
        return Data(bytes: p, count: n)
    }

    func writeBuffer(_ m: USBCIMessage, _ data: Data) {
        let n = min(data.count, m.transferLength)
        guard n > 0, let p = UnsafeMutableRawPointer(bitPattern: UInt(m.data1)) else { return }
        data.prefix(n).withUnsafeBytes { p.copyMemory(from: $0.baseAddress!, byteCount: n) }
    }

    func completeCurrent(_ ep: USBCIEndpointRef, status: USBCI.Status, length: Int) -> Bool {
        guard let e = endpointMachines[ep], var p = current(ep) else { return false }
        var total = (cursors[ep]?.length ?? 0) + length
        // A NoResponse message isn't completed: pass over it (and, after an error, over every
        // NoResponse message up to the one that ends the transfer, which reports the error).
        while p.pointee.control & USBCI.controlNoResponse != 0 {
            guard let next = Self.resolve(p + 1), next.pointee.control & USBCI.controlValid != 0 else {
                if status != .success {
                    logLine("usb: \(ep): an error on a NoResponse message with no message after it to report it")
                    return false
                }
                cursors[ep] = (p + 1, total)
                return true
            }
            if status == .success {
                cursors[ep] = (next, total)
                return true
            }
            p = next
            total = 0
        }
        do {
            try e.enqueueTransferCompletion(for: p, status: Self.ciStatus(status), transferLength: total)
            cursors[ep] = nil  // only now: a refused completion leaves the cursor where it was
            return true
        } catch {
            failed("completion on \(ep)", error as NSError)
            return false
        }
    }

    // MARK: frames

    /// The current frame and the tick it started on. `waiting`: if this frame was reported,
    /// wait (under 1 ms) for the next one; else nil means nothing new.
    private func currentFrame(waiting: Bool) -> (UInt64, UInt64) {
        if let f = clock.next(mach_absolute_time()) { return f }
        var tb = mach_timebase_info_data_t()
        mach_timebase_info(&tb)
        let ticks = clock.untilNext(mach_absolute_time())
        usleep(UInt32(min(1000, ticks * UInt64(tb.numer) / UInt64(max(1, tb.denom)) / 1000 + 1)))
        return clock.next(mach_absolute_time()) ?? (clock.last ?? 0, clock.origin + (clock.last ?? 0) * clock.ticksPerMs)
    }

    /// Frame updates every 100 ms while the controller is active (frequent enough that the kernel
    /// rarely needs ControllerFrameNumber, per the header).
    func frameUpdates(_ on: Bool) {
        frameTimer?.cancel()
        frameTimer = nil
        guard on else { return }
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now(), repeating: .milliseconds(100))
        t.setEventHandler { [weak self] in
            guard let self, let i = self.iface, i.controllerStateMachine.controllerState == IOUSBHostCIControllerStateActive,
                  let (frame, ts) = self.clock.next(mach_absolute_time()) else { return }
            do { try i.controllerStateMachine.enqueueUpdatedFrame(frame, timestamp: ts) }
            catch { self.failed("frame update", error as NSError) }
        }
        t.resume()
        frameTimer = t
    }

    // MARK: interest notifications (termination, exceptions)

    private static let registryLock = NSLock()
    private static var registry: [ObjectIdentifier: (iface: Unmanaged<IOUSBHostControllerInterface>, owner: Weak)] = [:]
    private struct Weak { weak var value: VirtualUSBController? }

    private static func register(_ c: VirtualUSBController, _ i: IOUSBHostControllerInterface) {
        registryLock.lock(); registry[ObjectIdentifier(i)] = (.passUnretained(i), Weak(value: c)); registryLock.unlock()
    }

    private static func unregister(_ i: IOUSBHostControllerInterface) {
        registryLock.lock(); registry[ObjectIdentifier(i)] = nil; registryLock.unlock()
    }

    /// kUSBHostMessageControllerException (any exception means the interface must go) and
    /// kIOMessageServiceIsTerminated. The refCon should be the interface object (UNCONFIRMED until
    /// a controller runs); one that matches none fails the only controller if there is one, and is
    /// logged and ignored otherwise (USBCI.interestTarget).
    private static let interest: IOServiceInterestCallback = { refCon, _, type, arg in
        let exception: UInt32 = 0xE000_5002, terminated: UInt32 = 0xE000_0010
        guard type == exception || type == terminated else { return }
        let why = type == exception ? "controller exception \(UInt(bitPattern: arg))" : "the kernel service terminated"
        registryLock.lock()
        let all = registry.values.map { (UInt(bitPattern: $0.iface.toOpaque()), $0.owner.value) }
        registryLock.unlock()
        let ref = UInt(bitPattern: refCon)
        guard let i = USBCI.interestTarget(refCon: ref, registered: all.map(\.0)), let c = all[i].1 else {
            log("usb: interest notification \(String(format: "0x%08x", type)) (\(why)) with refCon \(String(format: "0x%lx", ref)) matches no controller; ignored")
            return
        }
        if all[i].0 != ref { c.logLine(String(format: "usb: interest notification with refCon 0x%lx for the only controller", ref)) }
        c.queue.async { c.core.fail(why); c.onFailure?(why) }
    }

    /// The controller died (on the session queue): the session withdraws the offer.
    var onFailure: ((String) -> Void)?

    // MARK: what bound to a presented device (USBBoundDrivers)

    /// Every IOUSBHostDevice with these IDs on this controller (two identical devices are checked
    /// together): what is under it (interfaces, drivers, user clients, with the bundle that matched
    /// each), its interfaces and whether IOKit is still matching in its subtree. Empty if none is
    /// found (not enumerated yet, or gone); nil if the registry can't be read. This controller's
    /// devices are the ones below a registry entry that carries its `uuid`. Unconfirmed on a VM
    /// with the entitlement: if the kernel names the UUID differently, nothing is found and the
    /// session detaches the device (USBBindWatch fails closed).
    func boundDevices(vendor: UInt16, product: UInt16) -> [USBBoundDrivers.Device]? {
        guard let uuid = iface?.uuid.uuidString else { return nil }
        var it: io_iterator_t = 0
        guard IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching("IOUSBHostDevice"), &it) == KERN_SUCCESS else { return nil }
        defer { IOObjectRelease(it) }
        var out: [USBBoundDrivers.Device] = []
        while case let dev = IOIteratorNext(it), dev != 0 {
            defer { IOObjectRelease(dev) }
            guard Self.number(dev, "idVendor") == Int(vendor), Self.number(dev, "idProduct") == Int(product),
                  Self.underController(dev, uuid: uuid) else { continue }
            var busy: UInt32 = 0
            let busyRead = IOServiceGetBusyState(dev, &busy) == KERN_SUCCESS
            var d = USBBoundDrivers.Device(entries: [], interfaces: [], busy: !busyRead || busy != 0)
            Self.collect(dev, into: &d, interface: nil, depth: 0)
            out.append(d)
        }
        return out
    }

    private static func number(_ e: io_registry_entry_t, _ key: String) -> Int? {
        (IORegistryEntryCreateCFProperty(e, key as CFString, kCFAllocatorDefault, 0)?.takeRetainedValue() as? NSNumber)?.intValue
    }

    /// An ancestor (in the service plane, up to 8 levels) has a string property equal to `uuid`.
    private static func underController(_ e: io_registry_entry_t, uuid: String) -> Bool {
        var cur = e
        IOObjectRetain(cur)
        defer { IOObjectRelease(cur) }
        for _ in 0..<8 {
            var parent: io_registry_entry_t = 0
            guard IORegistryEntryGetParentEntry(cur, kIOServicePlane, &parent) == KERN_SUCCESS else { return false }
            IOObjectRelease(cur)
            cur = parent
            var props: Unmanaged<CFMutableDictionary>?
            if IORegistryEntryCreateCFProperties(cur, &props, kCFAllocatorDefault, 0) == KERN_SUCCESS,
               let d = props?.takeRetainedValue() as? [String: Any],
               d.values.contains(where: { ($0 as? String)?.caseInsensitiveCompare(uuid) == .orderedSame }) {
                return true
            }
        }
        return false
    }

    /// `e`'s descendants in the service plane (depth-first, 6 levels at most): each entry's class
    /// and CFBundleIdentifier, and each IOUSBHostInterface with what is directly under it.
    private static func collect(_ e: io_registry_entry_t, into d: inout USBBoundDrivers.Device, interface: Int?, depth: Int) {
        guard depth < 6 else { return }
        var it: io_iterator_t = 0
        guard IORegistryEntryGetChildIterator(e, kIOServicePlane, &it) == KERN_SUCCESS else { return }
        defer { IOObjectRelease(it) }
        while case let child = IOIteratorNext(it), child != 0 {
            defer { IOObjectRelease(child) }
            var buf = [CChar](repeating: 0, count: 128)
            let cls = IOObjectGetClass(child, &buf) == KERN_SUCCESS ? String(cString: buf) : "?"
            let bundle = IORegistryEntryCreateCFProperty(child, "CFBundleIdentifier" as CFString, kCFAllocatorDefault, 0)?.takeRetainedValue() as? String
            let entry = USBBoundDrivers.Entry(cls, bundle: bundle)
            d.entries.append(entry)
            if let i = interface { d.interfaces[i].bound.append(entry) }
            if IOObjectConformsTo(child, "IOUSBHostInterface") != 0 {
                d.interfaces.append(.init(config: number(child, "bConfigurationValue").flatMap(UInt8.init(exactly:)),
                                          number: number(child, "bInterfaceNumber").flatMap(UInt8.init(exactly:)), bound: []))
                collect(child, into: &d, interface: d.interfaces.count - 1, depth: depth + 1)
            } else {
                collect(child, into: &d, interface: nil, depth: depth + 1)
            }
        }
    }
}

enum USBControllerError: Error, CustomStringConvertible {
    case notEntitled
    case createFailed(String)

    var description: String {
        switch self {
        case .notEntitled: return "this build isn't signed with \(VirtualUSBController.entitlement) (it needs Apple's approval)"
        case let .createFailed(why): return why
        }
    }
}
