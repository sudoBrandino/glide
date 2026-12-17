import Foundation
import GlideCore

/// One session's USB redirection (PROTOCOL.md §8, USB_REDIRECTION.md §6): HostUSBDevices, the
/// virtual controller (VirtualUSBController.swift) and the glue between them, on the session
/// queue. The session makes one when the viewer set caps bit 18. It sends nothing, and makes no
/// HostUSBDevices, unless host.json `usb` is on, the session is a LAN session (Glide Cloud sessions
/// wait for the grant's `usb` object, §4.5), the managed `DisableUSBRedirection` isn't set, and the
/// controller came up, which today takes Apple's entitlement: until then no UsbCaps ever goes out.
final class SessionUSB {
    private let sessionId: Int
    private let queue: DispatchQueue
    private let permissions: CloudPermissions?
    private let write: (USBMessage) -> Void
    private var settings: USBSettings?
    private var managedOff: Bool
    private var controller: VirtualUSBController?
    /// Why the last attempt to start a controller failed (not retried in this session).
    private var controllerFailure: String?
    private var devices: HostUSBDevices?
    private var glue: USBRedirectHost?
    /// ServerHello and the other caps went out: UsbCaps may follow.
    private var ready = false
    private var stopped = false
    private var flushing = false
    private var flushAgain = false
    private var ignoredLimiter = LineLimiter(noun: "ignored UsbAttach line")
    /// Detach and refusal lines: a viewer can have attaches refused as fast as it likes.
    private var detachLimiter = LineLimiter(noun: "UsbDetach line")
    /// "presented" lines: a viewer can attach and detach a device as fast as it likes.
    private var presentLimiter = LineLimiter(noun: "presented line")
    /// The presented devices' driver watches (USBBindWatch), by device id.
    private var watches: [UInt32: USBBindWatch] = [:]

    /// `write`: hands a message to the session (whose managed-session filter applies too).
    init(sessionId: Int, queue: DispatchQueue, settings: USBSettings?, permissions: CloudPermissions?,
         managedOff: Bool = ManagedConfig.usbRedirectionDisabled(), write: @escaping (USBMessage) -> Void) {
        self.sessionId = sessionId
        self.queue = queue
        self.settings = settings
        self.permissions = permissions
        self.managedOff = managedOff
        self.write = write
    }

    private func say(_ s: String) { log("session \(sessionId): usb: \(s)") }

    /// After ServerHello and the other caps (SkCaps included, §8.1 step 2). DisableUSBRedirection
    /// is read again: it may have changed since the session was made.
    func start() {
        guard !stopped, !ready else { return }
        ready = true
        managedOff = ManagedConfig.usbRedirectionDisabled()
        update(first: true)
    }

    /// Settings → Sharing or DisableUSBRedirection changed (applies at once: a new UsbCaps, §8.1
    /// step 3). DisableUSBRedirection is read again either way.
    func settingsChanged(_ s: USBSettings?) {
        guard !stopped else { return }
        settings = s
        managedOff = ManagedConfig.usbRedirectionDisabled()
        if ready { update(first: false) }
    }

    func receive(_ m: USBMessage) {
        guard !stopped, let d = devices else { return }  // nothing is accepted before UsbCaps (§8.6)
        d.receive(m)
        flush()
    }

    /// The session ended: every device detaches with it (§8.3 "Session end"), the controller goes.
    func stop() {
        guard !stopped else { return }
        stopped = true
        for l in ignoredLimiter.flush() + detachLimiter.flush() + presentLimiter.flush() { say(l) }
        watches = [:]
        devices = nil
        glue = nil
        controller?.stop()
        controller = nil
    }

    /// Whether this session would present devices now, and if not why (for the log).
    private var wanted: (Bool, String) {
        if settings?.isEnabled != true { return (false, "off on this Mac (Settings → Sharing)") }
        if managedOff { return (false, "turned off by DisableUSBRedirection") }
        if permissions != nil { return (false, "not in Glide Cloud sessions yet") }
        return (true, "")
    }

    private func update(first: Bool) {
        let (want, why) = wanted
        if want { USBDriverScan.refreshIfStale() }
        if want && controller == nil && controllerFailure == nil { startController() }
        let offer = USBPolicy.offer(settings: settings, permissions: permissions, controller: controller?.core, managedOff: managedOff)
        if first && !offer.canStart {
            say("the viewer can share USB devices; \(want ? "this Mac can't present them (\(controllerFailure ?? "no controller"))" : why)")
        }
        if devices == nil {
            // Made only once something can be offered: before that the session sends nothing.
            guard offer.canStart, let c = controller else { return }
            let d = HostUSBDevices(negotiated: true)
            d.driverMatch = { [weak self] v, p in
                let m = USBDriverScan.match(vendor: v, product: p)
                if let m, let self {
                    // The viewer hears only that a driver matches; which one is for this log.
                    self.sayDetach("UsbAttach for \(String(format: "%04x:%04x", v, p)) refused: the macOS driver \(m) matches it")
                }
                return m
            }
            devices = d
            c.core.devices = d
            glue = USBRedirectHost(devices: d, controller: c.core)
        } else if let c = controller, let d = devices, glue?.controller !== c.core {
            c.core.devices = d
            glue = USBRedirectHost(devices: d, controller: c.core)
        }
        guard let d = devices else { return }
        let before = d.offer
        d.setOffer(offer)  // a narrower one detaches what it no longer covers (§8.1 step 3)
        if d.offer != before {
            say(offer.isOpen ? "offering \(offer.categories.names.joined(separator: ", ")), up to \(offer.maxDevices) devices" : "withdrawn (\(want ? controllerFailure ?? "controller stopped" : why))")
        }
        flush()  // the detaches reach the controller (its ports disconnect) before it goes
        if controller != nil && (!want || controllerFailure != nil) { stopController() }
    }

    private func startController() {
        switch VirtualUSBController.start(queue: queue, log: { [weak self] in self?.say($0) }) {
        case let .success(c):
            controller = c
            c.core.onWork = { [weak self] in self?.flush() }
            c.onFailure = { [weak self] why in
                guard let self else { return }
                self.controllerFailure = why
                self.update(first: false)
            }
        case let .failure(e):
            controllerFailure = e.description
            say("controller unavailable: \(e)")
        }
    }

    private func stopController() {
        controller?.stop()
        controller = nil
        glue = nil
    }

    /// Deliver the device channels' events to the controller, then write what they hand back
    /// (control messages first). Reentrant calls (a completion that submits) run once more after.
    private func flush() {
        if flushing { flushAgain = true; return }
        flushing = true
        defer { flushing = false }
        repeat {
            flushAgain = false
            guard let d = devices else { return }
            for e in glue?.pump() ?? [] { logEvent(e) }
            while let m = d.pollControl() {
                if case let .detach(id, reason, detail) = m {
                    sayDetach("device \(id) detached (reason \(reason)\(detail.isEmpty ? "" : ": \(detail)"))")
                }
                write(m)
            }
            while let m = d.pollData() { write(m) }
        } while flushAgain
    }

    /// A detach or refusal line, at most LineLimiter.perSecond a second.
    private func sayDetach(_ line: String) {
        for l in detachLimiter.admit([line], now: ProcessInfo.processInfo.systemUptime) { say(l) }
    }

    /// While a device is presented, look at what macOS bound to it every USBBindWatch.every
    /// seconds and detach it (reason 2) if a driver outside HID and CCID took it (USBBoundDrivers),
    /// or if no look settles it for USBBindWatch.deadline seconds (it fails closed): the descriptor
    /// check can't see drivers that match by IDs alone that USBDriverIndex missed, or one
    /// installed or matched later.
    private func watchDrivers(_ id: UInt32, vendor: UInt16, product: UInt16, configs: [[UInt8]]) {
        watches[id] = USBBindWatch(now: ProcessInfo.processInfo.systemUptime)
        scheduleLook(id, vendor: vendor, product: product, configs: configs)
    }

    private func scheduleLook(_ id: UInt32, vendor: UInt16, product: UInt16, configs: [[UInt8]]) {
        queue.asyncAfter(deadline: .now() + USBBindWatch.every) { [weak self] in
            guard let self, !self.stopped, var w = self.watches[id] else { return }
            guard let d = self.devices, d.isPresented(id), let c = self.controller else {
                self.watches[id] = nil
                return
            }
            let look = c.boundDevices(vendor: vendor, product: product)
            let verdict = w.look(look, configs: configs, now: ProcessInfo.processInfo.systemUptime)
            self.watches[id] = w
            switch verdict {
            case .keep:
                self.scheduleLook(id, vendor: vendor, product: product, configs: configs)
            case let .eject(why):
                self.watches[id] = nil
                self.say("device \(id): \(why)")
                d.eject(id, reason: USB.notAllowed, detail: "a macOS driver outside HID and smart card bound to it, or its drivers couldn't be checked")
                self.flush()
            }
        }
    }


    private func logEvent(_ e: HostUSBDevices.Event) {
        switch e {
        case let .present(id, info):
            let a = info.attach
            let line = "device \(id) “\(a.name)” (\(String(format: "%04x:%04x", a.vendor, a.product)), \(info.categories.names.joined(separator: "+"))) presented"
            for l in presentLimiter.admit([line], now: ProcessInfo.processInfo.systemUptime) { say(l) }
            let configs = info.descriptors.compactMap { k, v -> (UInt8, [UInt8])? in
                if case let .config(i) = k { return (i, v) } else { return nil }
            }.sorted { $0.0 < $1.0 }.map(\.1)
            watchDrivers(id, vendor: a.vendor, product: a.product, configs: configs)
        case let .removed(id, reason, detail, byViewer, _):
            watches[id] = nil
            sayDetach("device \(id) \(byViewer ? "detached by the viewer" : "removed") (reason \(reason)\(detail.isEmpty ? "" : ": \(detail)"))")
        case let .ignored(id, why):
            // The viewer can send these as fast as it likes: at most LineLimiter.perSecond a second.
            for l in ignoredLimiter.admit(["UsbAttach \(id) ignored: \(why)"], now: ProcessInfo.processInfo.systemUptime) { say(l) }
        case .complete:
            break
        }
    }
}

/// Watches DisableUSBRedirection (a configuration profile or `defaults write`), so running
/// sessions follow it: checked when a profile changes (the MCX notification) and every 5 s
/// (ordinary preferences post nothing another process sees). `onChange` runs on the watch's
/// queue with the new value.
final class ManagedUSBWatch {
    static let shared = ManagedUSBWatch()
    private let queue = DispatchQueue(label: "glide.usb.policy", qos: .utility)
    private var timer: DispatchSourceTimer?
    private var observer: NSObjectProtocol?
    private var last = false
    private var handlers: [(Bool) -> Void] = []

    /// Adds a handler and starts watching (once).
    func onChange(_ f: @escaping (Bool) -> Void) {
        queue.async { [self] in
            handlers.append(f)
            guard timer == nil else { return }
            last = ManagedConfig.usbRedirectionDisabled()
            let t = DispatchSource.makeTimerSource(queue: queue)
            t.schedule(deadline: .now() + 5, repeating: 5, leeway: .seconds(1))
            t.setEventHandler { [weak self] in self?.check() }
            t.resume()
            timer = t
            observer = DistributedNotificationCenter.default().addObserver(
                forName: Notification.Name("com.apple.MCX._managementStatusChangedForDomains"), object: nil, queue: nil
            ) { [weak self] _ in self?.queue.async { self?.check() } }
        }
    }

    private func check() {
        let now = ManagedConfig.usbRedirectionDisabled()
        guard now != last else { return }
        last = now
        log("usb: DisableUSBRedirection is now \(now ? "set: USB redirection is off" : "unset")")
        for h in handlers { h(now) }
    }
}
