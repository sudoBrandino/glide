import ApplicationServices
import CoreServices
import Foundation
import GlideCore
import IOKit.pwr_mgt
import LocalAuthentication
import SystemConfiguration

// Power commands of one session (docs/PROTOCOL.md §12): what the viewer is offered, and what happens to
// what it asks for. The same as windows/src/host/power.rs.

/// What the system can do. Everything here may take a moment.
protocol PowerDesk {
    /// Bits of the actions this computer knows.
    var actions: UInt8 { get }
    /// nil = done, else `PowerStatus`.
    func act(_ a: PowerAction) -> UInt8?
    /// Empty: no privacy screen here.
    var privacy: PrivacyFeatures { get }
    var cards: [PowerCard] { get }
}

final class SessionPower {
    /// For the organization of a managed session: an accepted command, and what the screens do (`ended`: why).
    enum Note: Equatable {
        case command(PowerAction), hidden
        case shown(reason: UInt8)
    }

    /// After a command that was accepted, the next one has to wait.
    static let pause: TimeInterval = 2
    /// For the answer to reach the viewer before the system stops the network.
    static let flush: TimeInterval = 0.4
    /// So many wait at most. Nobody asks faster, and each one takes a moment.
    static let most = 16

    private let id: Int
    private let viewer: Data
    private let desk: PowerDesk
    private let hider: PrivacyHost
    /// Over Glide Cloud: that viewer isn't in this Mac's network, so it gets no cards.
    private let relayed: Bool
    private let send: (HostMessage) -> Void
    private let audit: (Note) -> Void
    private let endSession: () -> Void
    private let queue: DispatchQueue
    private let gate = NSLock()
    /// Under `gate`, not on `queue`: once the session is over, what still waits there isn't done any more.
    private var over = false, waiting = 0
    // On `queue`.
    private var allowed: (commands: Bool, hiding: Bool)
    private var caps: PowerCaps?
    private var accepted: TimeInterval?
    private var knownToHider = false

    init(id: Int, viewer: Data, desk: PowerDesk = MacPowerDesk(), hider: PrivacyHost = .shared, relayed: Bool,
         commands: Bool, hiding: Bool, audit: @escaping (Note) -> Void = { _ in }, send: @escaping (HostMessage) -> Void, endSession: @escaping () -> Void) {
        self.id = id; self.viewer = viewer; self.desk = desk; self.hider = hider; self.relayed = relayed
        self.audit = audit; self.send = send; self.endSession = endSession
        allowed = (commands, hiding)
        queue = DispatchQueue(label: "glide.power.\(id)")
    }

    /// After ServerHello and the other caps.
    func start() { queue.async { self.offer() } }

    /// Somebody at this Mac changed the switches: that means the viewer that is connected, too.
    func allow(commands: Bool, hiding: Bool) {
        queue.async { [self] in
            guard allowed != (commands, hiding) else { return }
            allowed = (commands, hiding)
            if caps != nil { offer() }
        }
    }

    func stop() {
        gate.withLock { over = true }
        queue.async { [self] in
            if knownToHider { hider.ended(session: id) }
        }
    }

    private var isOver: Bool { gate.withLock { over } }

    /// Something the viewer asks for, done in its turn.
    private func ask(_ f: @escaping (PowerCaps) -> Void) {
        let fits = gate.withLock { () -> Bool in
            guard !over, waiting < Self.most else { return false }
            waiting += 1
            return true
        }
        guard fits else { return }
        queue.async { [self] in
            gate.withLock { waiting -= 1 }
            if !isOver, let caps { f(caps) }
        }
    }

    private func offer() {
        guard !isOver else { return }
        let c = PowerCaps(actions: allowed.commands ? desk.actions : 0, flags: PowerCaps.unlocks, privacy: allowed.hiding ? desk.privacy : [],
                          cards: allowed.commands && !relayed ? PowerCard.best(desk.cards) : [])
        caps = c
        send(.powerCaps(c))
        if !knownToHider, c.hidesScreen {
            knownToHider = true
            let send = send, audit = audit
            hider.began(viewer: viewer, session: id, note: { audit($0 ? .hidden : .shown(reason: $1)) }) { send(.privacyState(on: $0, reason: $1)) }
        } else if knownToHider, !allowed.hiding {
            hider.forbid()
        }
    }

    func hide(_ on: Bool) {
        ask { [self] caps in
            guard caps.hidesScreen else {
                return send(.privacyState(on: false, reason: allowed.hiding ? PrivacyReason.failed : PrivacyReason.notAllowed))
            }
            log("session \(id): the viewer turns the privacy screen \(on ? "on" : "off")")
            if on { hider.turnOn(viewer: viewer) } else { hider.turnOff() }
        }
    }

    func command(_ wire: UInt8) {
        ask { [self] caps in
            let answer = { [self] status in send(.powerResult(action: wire, status: status)) }
            guard allowed.commands else { return answer(PowerStatus.notAllowed) }
            guard let a = PowerAction(rawValue: wire), caps.has(a) else { return answer(PowerStatus.notPossible) }
            let now = ProcessInfo.processInfo.systemUptime
            if let t = accepted, now - t < Self.pause { return answer(PowerStatus.failed) }
            accepted = now
            log("session \(id): the viewer asked for: \(a.words)")
            audit(.command(a))
            answer(PowerStatus.ok)
            Thread.sleep(forTimeInterval: Self.flush)
            // The network may stop in the middle of anything.
            if a == .sleep { endSession() }
            // An app with unsaved work can stop a restart when Glide is gone already, and with it what would
            // lock the Mac.
            if a.endsSession { hider.finish() }
            if let status = desk.act(a) {
                log("session \(id): \(a.words): the system didn't do it (status \(status))")
                answer(status)
            }
        }
    }
}

struct MacPowerDesk: PowerDesk {
    var actions: UInt8 { PowerAction.allCases.reduce(0) { $0 | $1.bit } }

    func act(_ a: PowerAction) -> UInt8? {
        switch a {
        case .lock:
            guard let why = LockNow.lock() else { return nil }
            log("lock: \(why)")
            return PowerStatus.failed
        case .sleep:
            let port = IOPMFindPowerManagement(mach_port_t(MACH_PORT_NULL))
            guard port != 0 else { return PowerStatus.failed }
            defer { IOServiceClose(port) }
            return IOPMSleepSystem(port) == kIOReturnSuccess ? nil : PowerStatus.failed
        case .signOut: return LoginWindow.ask(LoginWindow.logOut)
        case .restart: return LoginWindow.ask(LoginWindow.restart)
        case .shutDown: return LoginWindow.ask(LoginWindow.shutDown)
        }
    }

    /// The black windows and the event tap need what a session needs anyway.
    var privacy: PrivacyFeatures {
        guard ControlAccess.all, CGPreflightScreenCaptureAccess() else { return [] }
        let black: PrivacyFeatures = [.available, .ignoresLocal]
        return black.union(LockNow.protection)
    }

    var cards: [PowerCard] {
        var kinds: [String: UInt8] = [:]
        for i in (SCNetworkInterfaceCopyAll() as? [SCNetworkInterface]) ?? [] {
            guard let name = SCNetworkInterfaceGetBSDName(i) as String?, let type = SCNetworkInterfaceGetInterfaceType(i) as String? else { continue }
            if type == kSCNetworkInterfaceTypeEthernet as String { kinds[name] = PowerCard.wired }
            if type == kSCNetworkInterfaceTypeIEEE80211 as String { kinds[name] = PowerCard.wifi }
        }
        var macs: [String: [UInt8]] = [:], ips: [(name: String, ip: IPv4)] = []
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0 else { return [] }
        defer { freeifaddrs(list) }
        var next = list
        while let i = next?.pointee {
            next = i.ifa_next
            guard let addr = i.ifa_addr else { continue }
            let name = String(cString: i.ifa_name)
            guard kinds[name] != nil, i.ifa_flags & UInt32(IFF_UP) != 0, i.ifa_flags & UInt32(IFF_RUNNING) != 0 else { continue }
            switch Int32(addr.pointee.sa_family) {
            case AF_LINK:
                let raw = UnsafeRawPointer(addr)
                let head = raw.loadUnaligned(as: sockaddr_dl.self)
                guard head.sdl_alen == 6, let data = MemoryLayout<sockaddr_dl>.offset(of: \.sdl_data) else { continue }
                macs[name] = [UInt8](UnsafeRawBufferPointer(start: raw + data + Int(head.sdl_nlen), count: 6))
            case AF_INET:
                let a = UnsafeRawPointer(addr).loadUnaligned(as: sockaddr_in.self)
                ips.append((name, IPv4(UInt32(bigEndian: a.sin_addr.s_addr))))
            default: break
            }
        }
        let wakes = Self.wakeSetting()
        return ips.compactMap { i in
            guard let mac = macs[i.name], let kind = kinds[i.name] else { return nil }
            // macOS wakes over Wi-Fi only with help from some routers and devices, so it isn't promised.
            let wake: UInt8 = wakes == false ? PowerCard.wakeOff : wakes == true && kind == PowerCard.wired ? PowerCard.wakeOn : 0
            return PowerCard(mac: mac, kind: kind, wake: wake, ip: i.ip)
        }
    }

    /// System Settings → Energy (Battery → Options) → Wake for network access.
    private static func wakeSetting() -> Bool? {
        let p = Process(), out = Pipe()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/pmset")
        p.arguments = ["-g"]
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        guard (try? p.run()) != nil else { return nil }
        let text = String(decoding: out.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        p.waitUntilExit()
        return WakeSetting.parse(text)
    }
}

/// Locking this Mac.
enum LockNow {
    /// Starts it (`ScreenLock.isLocked` says when it's done), or says why it can't. `again`: how often that
    /// didn't lock it; every other time, the second way comes first.
    static func lock(again: Int = 0) -> String? {
        if again % 2 == 0 { return system() || shortcut() ? nil : "macOS didn't lock the screen" }
        return shortcut() || system() ? nil : "macOS didn't lock the screen"
    }

    private static let mark = NSLock()
    nonisolated(unsafe) private static var taken: TimeInterval?

    /// Nobody gets in without signing in. Also when Glide locked it while a screen saver ran: then macOS asks for the
    /// password, but goes on to say that it is due later (`ScreenLock.needsPassword`; seen on macOS 27.3).
    static var isLocked: Bool { isLocked(ScreenLock.session, now: Date().timeIntervalSince1970) }

    static func isLocked(_ session: [String: Any]?, now: TimeInterval) -> Bool {
        if ScreenLock.needsPassword(session, now: now) { return true }
        guard ScreenLock.isLocked(session), let due = ScreenLock.passwordDue(session) else { return false }
        return mark.withLock { taken == due }
    }

    /// macOS took the lock. That time tells this lock from the next screen saver, which has another one.
    static func tookLock(_ session: [String: Any]?) {
        mark.withLock { taken = ScreenLock.passwordDue(session) }
    }

    /// What the Apple menu's Lock Screen does; there is no public call for it.
    private static func system() -> Bool {
        typealias Lock = @convention(c) () -> Int32
        guard let login = dlopen("/System/Library/PrivateFrameworks/login.framework/Versions/Current/login", RTLD_LAZY),
              let f = dlsym(login, "SACLockScreenImmediate") else { return false }
        guard unsafeBitCast(f, to: Lock.self)() == 0 else { return false }
        tookLock(ScreenLock.session)
        return true
    }

    /// Its shortcut, Control-Command-Q.
    private static func shortcut() -> Bool {
        guard ControlAccess.all, let down = CGEvent(keyboardEventSource: nil, virtualKey: 12, keyDown: true),
              let up = CGEvent(keyboardEventSource: nil, virtualKey: 12, keyDown: false) else { return false }
        for e in [down, up] {
            e.flags = [.maskControl, .maskCommand]
            e.post(tap: .cghidEventTap)
        }
        return true
    }

    /// System Settings → Lock Screen → "Require password…". nil: macOS doesn't say.
    static func passwordAfterLock() -> PasswordAfterLock? {
        let p = Process(), out = Pipe(), over = DispatchSemaphore(value: 0)
        p.executableURL = URL(fileURLWithPath: "/usr/sbin/sysadminctl")
        p.arguments = ["-screenLock", "status"]
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = out
        p.standardError = out
        p.terminationHandler = { _ in over.signal() }
        guard (try? p.run()) != nil else { return nil }
        guard over.wait(timeout: .now() + 2) == .success else {
            p.terminate()
            return nil
        }
        // One line: it fits into the pipe.
        return PasswordAfterLock.parse(String(decoding: out.fileHandleForReading.availableData, as: UTF8.self))
    }

    /// Whether the lock keeps anybody out.
    static var protection: PrivacyFeatures {
        var error: NSError?
        if LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: &error) { return .locks }
        return error?.domain == LAErrorDomain && error?.code == LAError.passcodeNotSet.rawValue ? [] : [.locks, .passwordUnknown]
    }
}

/// Sign out, restart and shut down are requests to macOS' loginwindow, which asks the apps to quit first.
/// The first one makes macOS ask at this Mac whether Glide may send them (Privacy & Security → Automation).
enum LoginWindow {
    /// `kAEReallyLogOut`, `kAERestart`, `kAEShutDown`: without another question.
    static let logOut: AEEventID = 0x726C_676F  // rlgo
    static let restart: AEEventID = 0x7265_7374  // rest
    static let shutDown: AEEventID = 0x7368_7574  // shut
    private static let core: AEEventClass = 0x6165_7674  // aevt

    private static let question = OneAtATime()

    /// nil = sent, else `PowerStatus`.
    static func ask(_ event: AEEventID) -> UInt8? {
        let target = loginwindow()
        switch permission(target, event, ask: false) {
        case 0: break
        case -1744:  // macOS hasn't asked yet; the call returns once somebody answered
            question.start { _ = permission(loginwindow(), event, ask: true) }
            return PowerStatus.needsPermission
        case -1743: return PowerStatus.needsPermission  // refused before
        case let e:
            log("power: no answer from loginwindow (\(e))")
            return PowerStatus.failed
        }
        let e = NSAppleEventDescriptor(eventClass: core, eventID: event, targetDescriptor: target, returnID: -1, transactionID: 0)
        do { _ = try e.sendEvent(options: [.noReply], timeout: 10) } catch {
            log("power: loginwindow refused (\((error as NSError).code))")
            return PowerStatus.failed
        }
        return nil
    }

    private static func loginwindow() -> NSAppleEventDescriptor { NSAppleEventDescriptor(bundleIdentifier: "com.apple.loginwindow") }

    private static func permission(_ target: NSAppleEventDescriptor, _ event: AEEventID, ask: Bool) -> OSStatus {
        guard let address = target.aeDesc else { return -1 }
        return withExtendedLifetime(target) { AEDeterminePermissionToAutomateTarget(address, core, event, ask) }
    }
}

/// Runs something that may take long, unless it runs already: a question that nobody answers must not be
/// asked once more by every command.
final class OneAtATime: @unchecked Sendable {
    private let lock = NSLock()
    private var runs = false

    @discardableResult
    func start(_ f: @escaping @Sendable () -> Void) -> Bool {
        let mine = lock.withLock { () -> Bool in
            defer { runs = true }
            return !runs
        }
        guard mine else { return false }
        DispatchQueue.global().async { [self] in
            f()
            lock.withLock { runs = false }
        }
        return true
    }
}
