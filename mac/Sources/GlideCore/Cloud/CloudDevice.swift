import CryptoKit
import Foundation

/// One app's Glide Cloud membership (docs/ENTERPRISE.md §5.1, §6.4, §7, §11): managed config →
/// stored enrollment or `POST /v1/enroll` → hub connection, org settings (cached in the
/// enrollment so they apply from launch), heartbeat, client audit, and revocation. UI-free;
/// glide-host and glide-viewer show its `Status` and act on its events. All state is on `queue`;
/// callbacks run there.
public final class CloudDevice: @unchecked Sendable {
    public enum State: Equatable, Sendable {
        /// No `CloudURL` in the managed configuration.
        case unmanaged
        case enrolling
        /// Enrolled; `connected` = the hub socket is up.
        case enrolled(connected: Bool)
        /// Can't enroll or connect right now (retrying unless `final`).
        case failed(String, final: Bool)
        /// The cloud revoked this device (or its token stopped working): the credentials were
        /// deleted; the last org settings still apply (§6.7).
        case revoked(String)
    }

    public struct Status: Equatable, Sendable {
        public var state: State = .unmanaged
        public var cloudURL: URL?
        public var orgName: String?
        public var orgSlug: String?
        public var deviceName: String?
        public var tags: [String] = []
        public var deviceId: String?
        public var enrolledAt: String?
        /// Last known org settings (nil when never enrolled). Kept after a revocation.
        public var settings: OrgSettings?
        public var policy: ManagedPolicy
        /// Problems in the managed configuration.
        public var configProblems: [String] = []
        public var disableLANMode = false
        /// `GET /v1/device` answered a non-revocation 401 `refusedAfter` times in a row (§6.2):
        /// the cloud doesn't accept this device's token. Retrying continues; cleared by the next
        /// hub connection or device answer.
        public var credentialsRefused = false

        public var isEnrolled: Bool { if case .enrolled = state { return true }; return false }
        /// Managed by an org (enrolled, or enrolling from a configuration profile).
        public var isManaged: Bool { state != .unmanaged }

        /// "Managed by Example Corp" / "Connecting to Glide Cloud…" for menus and Settings.
        public var summary: String {
            switch state {
            case .unmanaged: return "Not managed"
            case .enrolling: return "Enrolling with Glide Cloud…"
            case let .enrolled(connected):
                return "Managed by \(orgName ?? "your organization")" + (connected ? "" : credentialsRefused ? " (credentials refused, retrying)" : " (offline)")
            case let .failed(why, _): return "Glide Cloud: \(why)"
            case let .revoked(why): return "Removed from \(orgName ?? "the organization")" + (why.isEmpty ? "" : " (\(why))")
            }
        }
    }

    public let kind: DeviceKind
    public let queue = DispatchQueue(label: "glide.cloud.device")
    public let store: EnrollmentStore
    public let audit: AuditReporter
    /// `status` and `client` are written on `queue` but read from any thread (the host's
    /// policy and audit lookups, the UI): every access goes through `stateLock`.
    private let stateLock = NSLock()
    private var statusValue: Status
    private var clientValue: CloudClient?
    public private(set) var status: Status {
        get { stateLock.lock(); defer { stateLock.unlock() }; return statusValue }
        set { stateLock.lock(); statusValue = newValue; stateLock.unlock() }
    }
    public private(set) var client: CloudClient? {
        get { stateLock.lock(); defer { stateLock.unlock() }; return clientValue }
        set { stateLock.lock(); clientValue = newValue; stateLock.unlock() }
    }

    public var onStatus: (Status) -> Void = { _ in }
    /// Hub events other than `connected`, `settings` and `revoked` (handled here first).
    public var onHubEvent: (HubEvent) -> Void = { _ in }
    /// The device was revoked: end managed sessions (the enrollment is already deleted).
    public var onRevoked: (String) -> Void = { _ in }
    public var log: (String) -> Void = { _ in }

    private let publicKey: Data
    /// Proves the key on enrollment (`EnrollmentProof`); never leaves this object.
    private let identity: Curve25519.KeyAgreement.PrivateKey
    private let config: ManagedConfig
    private let appVersion: String
    private let transport: CloudHTTPTransport
    private let wsFactory: CloudWebSocketFactory
    private var hub: HubClient?
    private var enrollBackoff = EnrollRetry.backoff()
    private var heartbeatTimer: DispatchSourceTimer?
    private var lastHeartbeat: Date?
    private var started = false

    public init(kind: DeviceKind, identity: Curve25519.KeyAgreement.PrivateKey, store: EnrollmentStore, config: ManagedConfig,
                appVersion: String = GlideVersion.version, transport: CloudHTTPTransport = URLSessionTransport.shared,
                wsFactory: @escaping CloudWebSocketFactory = URLSessionWebSocket.factory) {
        self.kind = kind
        self.identity = identity
        self.publicKey = identity.publicKey.rawRepresentation
        self.store = store
        self.config = config
        self.appVersion = appVersion
        self.transport = transport
        self.wsFactory = wsFactory
        audit = AuditReporter(send: { _ in throw CloudError.invalid("not enrolled") })
        var initial = Status(policy: ManagedPolicy(settings: nil, config: config, appVersion: appVersion))
        initial.cloudURL = config.cloudURL
        initial.configProblems = config.problems
        initial.disableLANMode = config.disableLANMode
        statusValue = initial
        // The cached settings apply right away (before any network), so `lan_mode: false` holds
        // from launch.
        if let url = config.cloudURL {
            if let e = try? store.load(), e.isFor(url) { apply(enrollment: e, state: .enrolled(connected: false)) }
            else if let r = store.loadRevoked(), r.isFor(url) { apply(revoked: r) }
        }
        audit.log = { [weak self] m in self?.log(m) }
        audit.send = { [weak self] b in
            guard let c = self?.client else { throw CloudError.invalid("not enrolled") }
            try await c.audit(b)
        }
    }

    public func start() {
        queue.async { [self] in
            guard !started else { return }
            started = true
            begin()
        }
    }

    /// Reads the stored enrollment and connects, or enrolls. On `queue`.
    private func begin() {
        guard let url = config.cloudURL else {
            setState(.unmanaged)
            return
        }
        let stored: Enrollment?
        do { stored = try store.load() } catch EnrollmentStore.Failure.damaged(let why) {
            // Not an enrollment any more: enroll again (LAN mode stays off meanwhile, §6.7).
            log("cloud: the enrollment is damaged (\(why)); enrolling again")
            store.wipe()
            stored = nil
        } catch {
            // Can't read it now: never re-enroll over it (its token may still be good); keep
            // the last known policy (LAN off when unknown) and try again later.
            let delay = enrollBackoff.next()
            log("cloud: \(error); retrying in \(Int(delay)) s")
            setState(.failed("can't read the stored enrollment", final: false))
            queue.asyncAfter(deadline: .now() + delay) { [self] in
                if started, case .failed(_, false) = status.state { begin() }
            }
            return
        }
        if let e = stored, e.isFor(url) {
            apply(enrollment: e, state: .enrolled(connected: false))
            connect(e)
        } else if stored == nil, let r = store.loadRevoked(), r.isFor(url) {
            // Revoked for this cloud: keep its last settings; no enrollment until the managed
            // CloudURL changes (the key is refused anyway, §5.1).
            log("cloud: this device was removed from the organization at \(url.absoluteString); its last settings still apply")
            apply(revoked: r)
            onStatus(status)
        } else {
            if stored != nil { log("cloud: the stored enrollment is for another cloud (\(stored!.cloudURL)); enrolling with \(url.absoluteString)") }
            enroll()
        }
    }

    public func stop() {
        queue.async { [self] in
            hub?.stop(); hub = nil
            heartbeatTimer?.cancel(); heartbeatTimer = nil
            started = false
        }
    }

    /// Sends a hub frame (host: `session_answer`, `session_state`).
    public func send(_ f: HubClientFrame) { queue.async { [self] in hub?.send(f) } }

    /// `send`, telling whether the frame reached a connected hub (`completion` on any queue).
    public func send(_ f: HubClientFrame, completion: @escaping (Bool) -> Void) {
        queue.async { [self] in
            if let hub { hub.send(f, completion: completion) } else { completion(false) }
        }
    }

    /// The current enrollment as stored (viewer: user token fields).
    public func enrollment() -> Enrollment? { try? store.load() }

    /// Read-modify-write of the stored enrollment (viewer: the user token).
    public func updateEnrollment(_ change: @escaping (inout Enrollment) -> Void) {
        queue.async { [self] in
            do { try store.update(change) } catch { log("cloud: \(error)") }
        }
    }

    /// A device call failed with `e`: `401 device_revoked` revokes; any other 401 is checked with
    /// `GET /v1/device` first (§6.2), and is otherwise transient.
    public func deviceCallFailed(_ e: CloudError) {
        if e.isRevocation { queue.async { [self] in revoked("device_revoked") } }
        else if e.isUnauthorized { confirmRevocation() }
    }

    /// Confirmed non-revocation 401s in a row before the status says "credentials refused".
    public static let refusedAfter = 3
    private var refusedCount = 0  // on `queue`

    /// Asks `GET /v1/device`: revoked only on `401 device_revoked`. Any other 401 counts towards
    /// "credentials refused"; an answer resets the count.
    public func confirmRevocation() {
        queue.async { [self] in
            guard let c = client else { return }
            Task {
                do {
                    _ = try await c.device()
                    queue.async { [self] in if client === c { setRefused(false) } }
                } catch let e as CloudError where e.isRevocation {
                    queue.async { [self] in if client === c { revoked("device_revoked") } }
                } catch let e as CloudError where e.isUnauthorized {
                    log("cloud: GET /v1/device answered 401 (not a revocation)")
                    queue.async { [self] in if client === c { setRefused(true) } }
                } catch {
                    log("cloud: GET /v1/device failed: \(error)")
                }
            }
        }
    }

    /// On `queue`. `true`: one more confirmed non-revocation 401; `false`: the cloud answered.
    private func setRefused(_ refused: Bool) {
        refusedCount = refused ? refusedCount + 1 : 0
        let now = refusedCount >= Self.refusedAfter
        guard now != status.credentialsRefused else { return }
        status.credentialsRefused = now
        if now { log("cloud: Glide Cloud keeps refusing this device's token (401, not a revocation); still retrying") }
        onStatus(status)
    }

    // MARK: Enrollment

    private func enroll() {
        guard let url = config.cloudURL else { return }
        guard let token = config.enrollmentToken else {
            setState(.failed("no enrollment token in the managed settings", final: true))
            return
        }
        setState(.enrolling)
        let req = EnrollRequest(enrollmentToken: token, kind: kind, publicKey: publicKey.hex,
                                name: config.deviceName ?? DeviceFacts.computerName, osVersion: DeviceFacts.osVersion,
                                appVersion: appVersion, tags: config.tags.isEmpty ? nil : config.tags)
        let c = CloudClient(baseURL: url, transport: transport)
        let identity = self.identity
        Task {
            do {
                let r = try await Self.enrollWithProof(c, req, identity: identity, origin: EnrollmentProof.origin(of: url), log: log)
                queue.async { [self] in enrolled(r, url: url, name: req.name) }
            } catch let e as CloudError {
                queue.async { [self] in enrollFailed(e) }
            } catch {
                queue.async { [self] in enrollFailed(.transport("\(error)")) }
            }
        }
    }

    /// Challenge, prove, enroll (§5.1). A proof the cloud refuses (`401 invalid_proof`: it
    /// expired, or a concurrent request used it) is tried once more with a fresh challenge; refused
    /// again, the error goes to the usual retry with backoff. A challenge that can't be answered is
    /// a retryable `.decoding` error.
    static func enrollWithProof(_ c: CloudClient, _ request: EnrollRequest, identity: Curve25519.KeyAgreement.PrivateKey, origin: String,
                                log: (String) -> Void) async throws -> EnrollResponse {
        var req = request
        var freshTries = 1
        while true {
            let ch = try await c.enrollChallenge(EnrollChallengeRequest(enrollmentToken: req.enrollmentToken, kind: req.kind, publicKey: req.publicKey))
            let mac: String
            do {
                mac = try EnrollmentProof.mac(identity: identity, origin: origin, challengeId: ch.challengeId, kind: req.kind.rawValue,
                                              serverPublicKey: ch.serverPublicKey)
            } catch { throw CloudError.decoding("unusable enrollment challenge: \(error)") }
            req.proof = EnrollProof(challengeId: ch.challengeId, mac: mac)
            do { return try await c.enroll(req) } catch let e as CloudError where EnrollRetry.isInvalidProof(e) && freshTries > 0 {
                freshTries -= 1
                log("cloud: the enrollment key proof was not accepted; trying once more with a fresh challenge")
            }
        }
    }

    /// An enrollment answer worth saving: a valid device id and a `gd_` token (a buggy answer
    /// saved as is would end in a 401 loop, §6.7).
    public static func plausible(_ r: EnrollResponse) -> Bool {
        CloudID.isValid(r.deviceId) && r.deviceToken.hasPrefix("gd_") && r.deviceToken.count > 3 && r.deviceToken.count <= 512
            && r.deviceToken.unicodeScalars.allSatisfy { $0.isASCII && $0.value > 0x20 && $0.value < 0x7F }
    }

    private func enrolled(_ r: EnrollResponse, url: URL, name: String) {
        guard started else { return }
        guard Self.plausible(r) else {
            enrollFailed(.decoding("the enrollment answer has no usable device id or token"))
            return
        }
        // Over nothing known: keys left out keep LAN mode off (§6.7). A wrong type: no settings
        // until the hub's `hello` (LAN stays off meanwhile).
        let settings: OrgSettings?
        do { settings = try r.settings.applied(to: nil) } catch {
            log("cloud: enrollment settings ignored: \(error)")
            settings = nil
        }
        var e = Enrollment(cloudURL: url.absoluteString, orgId: r.org.id, deviceId: r.deviceId, deviceToken: r.deviceToken,
                           enrolledAt: CloudTime.format(Date()), orgName: r.org.name, orgSlug: r.org.slug, deviceName: name, settings: settings)
        // Keep a viewer's sign-in across a re-enrollment with the same key? No: a new device token
        // means a new binding, and the user token is bound to the old one (§5.2).
        e.userToken = nil
        do { try store.save(e) } catch {
            log("cloud: \(error)")
            setState(.failed("\(error)", final: true))
            return
        }
        log("cloud: enrolled with \(r.org.name) as \(r.deviceId)")
        enrollBackoff.reset()
        apply(enrollment: e, state: .enrolled(connected: false))
        connect(e)
    }

    private func enrollFailed(_ e: CloudError) {
        guard started else { return }
        if EnrollRetry.isRevoked(e) {
            log("cloud: enrollment refused: this device was revoked")
            revoked("revoked by an administrator")
            return
        }
        if EnrollRetry.isTokenRefused(e) {
            log("cloud: enrollment refused: \(e)")
            setState(.failed("the enrollment token was refused (\(e.code ?? ""))", final: true))
            return
        }
        if EnrollRetry.isProofRequired(e) {
            log("cloud: enrollment refused: proof_required (this build sent no key proof)")
            setState(.failed(EnrollRetry.updateRequiredText, final: true))
            return
        }
        let delay = enrollBackoff.next()
        log("cloud: enrollment failed (\(e)); retrying in \(Int(delay)) s")
        setState(.failed("can't enroll: \(e)", final: false))
        queue.asyncAfter(deadline: .now() + delay) { [self] in
            if started, case .failed(_, false) = status.state { enroll() }
        }
    }

    // MARK: Hub

    private func connect(_ e: Enrollment) {
        guard let url = URL(string: e.cloudURL) else { return }
        let c = CloudClient(baseURL: url, deviceToken: e.deviceToken, userToken: e.validUserToken(), transport: transport)
        client = c
        let h = HubClient(request: { try c.hubRequest() }, factory: wsFactory, queue: queue)
        h.onEvent = { [weak self] ev in self?.hubEvent(ev) }
        hub = h
        h.start()
    }

    private func hubEvent(_ ev: HubEvent) {
        switch ev {
        case let .connected(_, u):
            setRefused(false)
            // Keys the hello leaves out keep their current value (§6.7).
            do { setSettings(try u.applied(to: status.settings)) } catch { log("cloud: hello settings ignored: \(error)") }
            setState(.enrolled(connected: true))
            refreshDevice()
            heartbeatIfDue()
        case let .settings(u):
            // Keys the frame leaves out keep their current value (§6.4).
            do { setSettings(try u.applied(to: status.settings)) } catch { log("cloud: settings frame ignored: \(error)") }
            onHubEvent(ev)
        case let .revoked(reason):
            revoked(reason)
        case .unauthorized:
            log("cloud: the hub answered 401; checking whether this device was revoked")
            confirmRevocation()
        case let .disconnected(retryIn, why):
            if status.isEnrolled { setState(.enrolled(connected: false)) }
            log("cloud: hub disconnected (\(why)); reconnecting in \(Int(retryIn.rounded())) s")
            onHubEvent(ev)
        case .offer, .invalidOffer, .cancel:
            onHubEvent(ev)
        }
    }

    /// Deletes the credentials but keeps `{cloud_url, revoked: true, settings}` and keeps
    /// applying those settings (§6.7): `lan_mode: false` stays in force.
    private func revoked(_ reason: String) {
        guard status.state != .unmanaged else { return }
        if case .revoked = status.state { return }
        log("cloud: this device is no longer enrolled (\(reason)); deleting its credentials, keeping the last org settings")
        hub?.stop(); hub = nil
        heartbeatTimer?.cancel(); heartbeatTimer = nil
        client = nil
        if let url = config.cloudURL {
            let r = RevokedEnrollment(cloudURL: url.absoluteString, settings: status.settings, orgName: status.orgName, revokedAt: CloudTime.format(Date()))
            do { try store.markRevoked(r) } catch {
                log("cloud: \(error); deleting the enrollment instead")
                store.wipe()
            }
        } else {
            store.wipe()
        }
        status.deviceId = nil
        setState(.revoked(reason == "device_revoked" ? "removed by an administrator" : reason))
        onRevoked(reason)
    }

    private func setSettings(_ s: OrgSettings) {
        guard s != status.settings else { return }
        status.settings = s
        status.policy = ManagedPolicy(settings: s, config: config, appVersion: appVersion)
        audit.includeFileNames = status.policy.auditFileNames
        do { try store.update { $0.settings = s } } catch { log("cloud: \(error)") }
        log("cloud: org settings: LAN mode \(s.lanMode ? "on" : "off"), local pairing \(s.allowLocalPairing ? "allowed" : "off"), minimum version \(s.minAppVersion ?? "none")")
        onStatus(status)
    }

    /// `GET /v1/device` on each hub connection (§6.7): name, tags and org name (they can change in
    /// the console). Its settings are not applied: the hub's `hello` and `settings` frames are the
    /// source. `401 device_revoked` means the device was revoked.
    private func refreshDevice() {
        guard let c = client else { return }
        Task {
            let d: DeviceInfo
            do { d = try await c.device() } catch let e as CloudError where e.isRevocation {
                queue.async { [self] in if client === c { revoked("device_revoked") } }
                return
            } catch {
                log("cloud: GET /v1/device failed: \(error)")
                return
            }
            queue.async { [self] in
                guard client === c else { return }
                if !d.org.name.isEmpty { status.orgName = d.org.name }
                if !d.org.slug.isEmpty { status.orgSlug = d.org.slug }
                if !d.name.isEmpty { status.deviceName = d.name }
                status.tags = d.tags
                let st = status
                _ = try? store.update { $0.orgName = st.orgName; $0.orgSlug = st.orgSlug; $0.deviceName = st.deviceName; $0.tags = st.tags }
                onStatus(status)
            }
        }
    }

    private func heartbeatIfDue() {
        if heartbeatTimer == nil {
            let t = DispatchSource.makeTimerSource(queue: queue)
            t.schedule(deadline: .now() + 6 * 3600, repeating: 6 * 3600)
            t.setEventHandler { [weak self] in self?.heartbeat() }
            t.resume()
            heartbeatTimer = t
        }
        if lastHeartbeat == nil { heartbeat() }
    }

    private func heartbeat() {
        guard let c = client else { return }
        lastHeartbeat = Date()
        let r = HeartbeatRequest(appVersion: appVersion, osVersion: DeviceFacts.osVersion)
        Task { try? await c.heartbeat(r) }
    }

    // MARK: Status

    private func apply(enrollment e: Enrollment, state: State) {
        status.orgName = e.orgName
        status.orgSlug = e.orgSlug
        status.deviceName = e.deviceName
        status.tags = e.tags ?? []
        status.deviceId = e.deviceId
        status.enrolledAt = e.enrolledAt
        status.settings = e.settings
        status.policy = ManagedPolicy(settings: e.settings, config: config, appVersion: appVersion)
        audit.includeFileNames = status.policy.auditFileNames
        status.state = state
    }

    private func apply(revoked r: RevokedEnrollment) {
        status.orgName = r.orgName
        status.deviceId = nil
        status.settings = r.settings
        status.policy = ManagedPolicy(settings: r.settings, config: config, appVersion: appVersion)
        status.state = .revoked("removed by an administrator")
    }

    private func setState(_ s: State) {
        status.state = s
        onStatus(status)
    }
}
