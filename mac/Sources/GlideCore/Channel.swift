import CryptoKit
import Foundation
import Network

/// Encrypted, framed message channel over a TCP NWConnection.
/// All callbacks are delivered on `queue`. `send` may be called from any thread.
public final class SecureChannel: @unchecked Sendable {
    public enum Role { case host, client }

    public let connection: NWConnection
    public let queue: DispatchQueue
    /// Set on the channel queue after the Noise exchange succeeds. Callers report
    /// this only after the peer passes authorization and the application hello.
    public private(set) var handshakeVersion: UInt16?
    private var sendCipher: RecordCipher?
    private var recvCipher: RecordCipher?
    private let sendLock = NSLock()
    private var inFlight = 0
    private let inFlightLock = NSLock()
    private var closed = false
    private var finishing = false
    private var receiving = false
    private var onFinish: (() -> Void)?

    public var onMessage: ((Data) -> Void)?
    /// Largest record body accepted. The host keeps this small until the viewer is authenticated
    /// and paired (pre-auth peers only send tiny auth-phase messages and ClientHello).
    public var maxRecordBytes = RecordCipher.maxRecord
    /// Record body limit before authentication (docs/PROTOCOL.md §2.4).
    public static let preAuthMaxRecord = 64 * 1024
    /// PairConfirm consists of the type, the vote and the authentication tag.
    public static let pairConfirmMaxRecord = 2 + 16

    /// Check the exchange on the wire, before an asynchronous UI callback can act on a
    /// premature success. The viewer checks the commitment before asking for confirmation.
    /// Guarded by sendLock since the user may answer on another queue.
    private enum ViewerPairing {
        case reveal, confirmation, result
        var maxRecord: Int { self == .reveal ? 1 + 32 + 16 : 2 + 16 }
    }
    private var viewerPairing: ViewerPairing?
    private var proofs = SessionProofs.off
    private var proofCancelled = false
    package func cancelProofWork() { sendLock.withLock { proofCancelled = true } }
    private var proofDeadline: TimeInterval = 0
    // The Mac's outer timer runs on the main queue, negotiation on the network queue.
    private var answered = false
    private var viewerProofEnd: TimeInterval?
    private var knownHost: Data?
    private static let viewerProofExtra: TimeInterval = 3
    package var hostAnswered: Bool { sendLock.withLock { answered } }

    /// Message 2 proved this key. Teardown can run before the write of message 3 completes.
    func judgeHost(_ key: Data, pinned: Data?, known: Set<Data>, pairAsked: Bool) -> Pins.Verdict {
        sendLock.withLock {
            let verdict = Pins.judge(key, pinned: pinned, known: known, pairAsked: pairAsked)
            if verdict == .known { knownHost = key }
            return verdict
        }
    }

    /// Pin the new address on the first answer or at teardown. An earlier
    /// settings write would invalidate the pending proof's pairing snapshot.
    package func takeKnownHost() -> Data? {
        sendLock.withLock {
            defer { knownHost = nil }
            return knownHost
        }
    }

    package static func slowConnection(_ host: String) -> String {
        "\(host) answered, but the connection is too slow."
    }

    package static func viewerTimedOut(_ error: Error?) -> Bool {
        switch error {
        case ProofReadError.timedOut?, ProofExchange.Failure.expired?: return true
        default: return false
        }
    }

    // Only called when committing to bit 1 after checking the host key. Keep the
    // original start, even if a route had to wait for the caller to accept it.
    func allowViewerProofTime() throws {
        guard clock() < proofDeadline else { throw ProofReadError.timedOut }
        proofDeadline += Self.viewerProofExtra
        sendLock.withLock { viewerProofEnd = proofDeadline }
    }

    package var remainingProofTime: TimeInterval {
        guard let end = sendLock.withLock({ viewerProofEnd }) else { return 0 }
        return max(0, end - clock())
    }

    /// Always wake at the old limit. Only a negotiated exchange can defer the
    /// same cancellable work item, at most once, through the first hello reply.
    package func scheduleViewerTimeout(on queue: DispatchQueue, _ item: DispatchWorkItem) {
        let original = DispatchTime.now() + 5
        queue.asyncAfter(deadline: original) { [weak self] in
            guard let self, !item.isCancelled else { return }
            let left = self.remainingProofTime
            if left > 0 {
                queue.asyncAfter(deadline: min(original + Self.viewerProofExtra, .now() + left), execute: item)
            } else {
                item.perform()
            }
        }
    }

    private var expectedProof: (ProofExchange, IdentityProof.Sender)?
    package private(set) var proofAnnounced = false
    package private(set) var proofRefusal: AuthCode?
    package private(set) var exchangedProofs = false
    private var identityPeer: Data?
    private var identityCheck = IdentityDetails.Outcome.one
    private var identitySession: IdentityDetails.Connection?

    /// Called only for the chosen channel, after accepting or sending ServerHello.
    package func showSessionIdentity(files: Bool = false) {
        guard let signer = proofs.signer, let peer = identityPeer else { return }
        sendLock.withLock {
            guard !closed, !finishing, identitySession == nil else { return }
            identitySession = signer.details.connected(peer, outcome: identityCheck, files: files)
        }
    }

    package static func localProofFailure(_ error: Error) -> Bool { error is ProofExchange.Failure }
    private var localX = Data()
    /// Host only. Recheck the session's live policy before signing and reading a hello.
    package var stillAdmitted: () -> Bool = { true }

    func configureProofs(_ route: SessionProofs, localKey: @autoclosure () -> Data, deadline: TimeInterval) {
        proofs = route
        if route.signer != nil {
            localX = localKey()
            proofDeadline = deadline
        }
    }

    func exchange(_ h: Data, peer: Data, host: Bool) -> ProofExchange {
        ProofExchange(route: proofs, h: h, viewer: host ? peer : localX, host: host ? localX : peer,
                      localHost: host) { [weak self] in
            guard let self else { return false }
            return self.clock() < self.proofDeadline && self.sendLock.withLock {
                !self.closed && !self.finishing && !self.proofCancelled
            }
        }
    }

    // Expiry while receiving is a failed peer attempt. Once the record is
    // complete, time spent verifying, saving or signing is local work.
    enum ProofReadError: Error { case timedOut }

    private func checkProofRead() throws {
        guard expectedProof != nil else { return }
        if sendLock.withLock({ closed || finishing || proofCancelled }) { throw ProofExchange.Failure.expired }
        if clock() >= proofDeadline {
            proofs.log("identity: no time left waiting for peer proof")
            throw ProofReadError.timedOut
        }
    }

    func expectProof(_ proof: ProofExchange, from sender: IdentityProof.Sender) throws {
        try proof.checkTime()
        expectedProof = (proof, sender)
    }

    public var onClose: ((Error?) -> Void)?

    /// Bytes handed to the network stack but not yet confirmed processed.
    public var bytesInFlight: Int { inFlightLock.lock(); defer { inFlightLock.unlock() }; return inFlight }
    private var processedTotal = 0
    /// Every byte the network stack has processed (taken into the socket) so far.
    public var bytesProcessedTotal: Int { inFlightLock.lock(); defer { inFlightLock.unlock() }; return processedTotal }
    /// Every byte given to this channel so far, and those of them that the network stack hasn't processed.
    public var outbound: (total: Int, inFlight: Int) { inFlightLock.withLock { (processedTotal + inFlight, inFlight) } }
    /// Bytes in the kernel's send buffer the peer hasn't acknowledged yet (TCP metadata; 0 before
    /// the connection is established). With `bytesInFlight`, the whole outbound backlog.
    public var socketUnackedBytes: Int {
        (connection.metadata(definition: NWProtocolTCP.definition) as? NWProtocolTCP.Metadata).map { Int($0.availableSendBuffer) } ?? 0
    }

    /// Monotonic clock for the liveness bookkeeping (uptime, seconds). Injectable for tests.
    public var clock: () -> TimeInterval = { TimeInterval(DispatchTime.now().uptimeNanoseconds) / 1e9 }
    /// When bytes of a record last arrived from the peer (or `startReceiving` was called); guarded
    /// by `inFlightLock`. Every arriving chunk counts, not only whole records: a 16 MiB record on a
    /// slow link takes longer than the read timeout and the peer can't ping in the middle of it.
    private var lastReceiveAt: TimeInterval?
    /// When outbound bytes last made progress: a send completed, or bytes were queued while none
    /// were in flight. Guarded by `inFlightLock`.
    private var lastSendProgressAt: TimeInterval = 0

    /// Seconds since record bytes last arrived from the peer (nil until `startReceiving`; the
    /// handshake doesn't count). Matches the Windows host's per-`recv` `SO_RCVTIMEO`.
    public var secondsSinceLastReceive: TimeInterval? {
        let now = clock()
        inFlightLock.lock(); defer { inFlightLock.unlock() }
        return lastReceiveAt.map { max(0, now - $0) }
    }

    /// Seconds outbound bytes have been waiting with no send progress (0 when nothing is in flight).
    /// Records are handed to the stack in `sendPiece` pieces, so this measures a stalled link (the
    /// peer stopped reading), not a slow one.
    public var sendStallSeconds: TimeInterval {
        let now = clock()
        inFlightLock.lock(); defer { inFlightLock.unlock() }
        return inFlight > 0 ? max(0, now - lastSendProgressAt) : 0
    }

    /// Largest piece of a record body handed to the stack in one send (see `sendStallSeconds`):
    /// a link counts as stalled below ~13 KB/s over a 5 s stall timeout.
    static let sendPiece = 64 * 1024

    private func addInFlight(_ n: Int) {
        let now = clock()
        inFlightLock.lock()
        // max: `now` is read outside the lock, so a racing thread may already have stored a later one.
        if inFlight == 0 { lastSendProgressAt = max(lastSendProgressAt, now) }
        inFlight += n
        inFlightLock.unlock()
    }

    private func sendProgressed(_ n: Int) {
        let now = clock()
        inFlightLock.lock()
        inFlight -= n
        processedTotal += n
        lastSendProgressAt = max(lastSendProgressAt, now)
        inFlightLock.unlock()
    }

    private func noteReceiveProgress() {
        let now = clock()
        inFlightLock.lock(); lastReceiveAt = max(lastReceiveAt ?? now, now); inFlightLock.unlock()
    }

    public init(connection: NWConnection, queue: DispatchQueue) {
        self.connection = connection
        self.queue = queue
    }

    public static func tcpParameters() -> NWParameters {
        let tcp = NWProtocolTCP.Options()
        tcp.noDelay = true
        tcp.enableKeepalive = true
        tcp.keepaliveIdle = 10
        tcp.keepaliveInterval = 5
        tcp.keepaliveCount = 3
        let p = NWParameters(tls: nil, tcp: tcp)
        p.serviceClass = .interactiveVideo
        return p
    }

    // MARK: Raw I/O

    private func readExactly(_ n: Int, _ done: @escaping (Result<Data, Error>) -> Void) {
        connection.receive(minimumIncompleteLength: n, maximumLength: n) { data, _, isComplete, error in
            if let error { done(.failure(error)); return }
            guard let data, data.count == n else { done(.failure(isComplete ? WireError.closed : WireError.truncated)); return }
            done(.success(data))
        }
    }

    /// Accumulator for `readRecordBytes`: a reference, so appending never copies what's there.
    private final class RecordBuffer {
        var data: Data
        init(capacity: Int) { data = Data(capacity: capacity) }
    }

    /// Like `readExactly`, for post-auth records: takes the bytes as they arrive and counts every
    /// chunk as receive progress (`secondsSinceLastReceive`), so a large record on a slow link
    /// isn't mistaken for a silent peer. If `sendFinal` starts mid-record, stops and drains
    /// instead (`done` is not called).
    private func readRecordBytes(_ n: Int, into buf: RecordBuffer? = nil, _ done: @escaping (Result<Data, Error>) -> Void) {
        let have = buf?.data.count ?? 0
        connection.receive(minimumIncompleteLength: 1, maximumLength: n - have) { [self] data, _, isComplete, error in
            if let error { done(.failure(error)); return }
            if expectedProof != nil, !isFinishing {
                do { try checkProofRead() } catch { done(.failure(error)); return }
            }
            let got = data?.count ?? 0
            if got > 0 { noteReceiveProgress() }
            // All of it in one callback (the common case): no copy.
            if buf == nil, let data, got == n { done(.success(data)); return }
            let acc = buf ?? RecordBuffer(capacity: n)
            if let data, got > 0 { acc.data.append(data) }
            // Complete even if the stream ended with it: the next read sees the EOF.
            if acc.data.count == n { done(.success(acc.data)); return }
            if isComplete { done(.failure(WireError.closed)); return }
            // minimumIncompleteLength 1: an empty, non-final callback shouldn't happen; don't spin.
            guard got > 0 else { done(.failure(WireError.truncated)); return }
            if isFinishing { drainRaw(remaining: Self.drainCap); return }
            readRecordBytes(n, into: acc, done)
        }
    }

    private func writeRaw(_ d: Data, _ done: ((Error?) -> Void)? = nil) {
        let count = d.count
        addInFlight(count)
        connection.send(content: d, completion: .contentProcessed { [weak self] err in
            self?.sendProgressed(count)
            done?(err)
        })
    }

    // MARK: Handshake (docs/PROTOCOL.md §1)

    /// Why a host-side handshake didn't complete.
    public enum HandshakeFailure: Error, CustomStringConvertible {
        /// A Glide v1 (password) viewer; it was sent the v1-style "unsupported version 2" reply.
        case v1Viewer
        /// Refused before authentication. After a v3 selection a policy change closes
        /// the connection without sending a second preamble.
        case refused(UInt16)
        public var description: String {
            switch self {
            case .v1Viewer: return "Glide v1 viewer (password protocol) — it was told to update"
            case .refused(let s): return "refused with status \(s)"
            }
        }
    }

    /// Result of the host side of the handshake: who the viewer is (authenticated by Noise XX).
    public struct HostAccepted {
        public let viewerKey: Data
        public let info: GlideHandshake.ViewerInfo
        /// n_h, to reveal if this connection pairs.
        public let hostNonce: Data
        public let handshakeHash: Data
        /// The connection's round trip, µs, with the viewer's part of the handshake in it.
        public let rttUs: UInt64
        package let expectsProof: Bool
    }

    private func readFrame(_ size: GlideHandshake.FrameSize = .ordinary, _ done: @escaping (Result<Data, Error>) -> Void) {
        readExactly(2) { [self] res in
            switch res {
            case .failure(let e): done(.failure(e))
            case .success(let h):
                let n = Int(h[h.startIndex]) | Int(h[h.startIndex + 1]) << 8
                // Check the two large, fixed-length frames before requesting any body bytes.
                do { try size.check(n) } catch { done(.failure(error)); return }
                readExactly(n, done)
            }
        }
    }

    /// Host (responder) side. `admission` runs after the ClientPreamble + msg1 arrived and before
    /// any DH: it returns the HostPreamble status (0 = continue; e.g. 3 = rate limited) and the
    /// msg2 flags (pairing window open). After the extra v3 round trip, `refreshFlags`
    /// checks policy again without a second admission. nil from the callback means paused.
    public func acceptHandshake(identity: Curve25519.KeyAgreement.PrivateKey, proofs: SessionProofs = .off,
                                deadline: TimeInterval = .infinity,
                                admission: @escaping () -> (status: UInt16, flags: UInt8),
                                refreshFlags: (() -> UInt8?)? = nil,
                                completion: @escaping (Result<HostAccepted, Error>) -> Void) {
        configureProofs(proofs, localKey: identity.publicKey.rawRepresentation, deadline: deadline)
        readExactly(4) { [self] res in
            guard case .success(let magic) = res else { if case .failure(let e) = res { completion(.failure(e)) }; return }
            if magic == GlideHandshake.magicV1 {
                // v1 viewer: let it finish its 54-byte ClientHandshake, answer with the v1 layout
                // carrying version 2 (it reports "unsupported protocol version 2"), then give up.
                // Admission applies here too, so a rate-limited (or paused-host) peer gets no reply.
                readExactly(GlideHandshake.v1ClientSize - 4) { [self] res in
                    if case .failure(let e) = res { completion(.failure(e)); return }
                    let (status, _) = admission()
                    guard status == GlideHandshake.statusOK else { completion(.failure(HandshakeFailure.refused(status))); return }
                    writeRaw(GlideHandshake.v1Rejection()) { _ in completion(.failure(HandshakeFailure.v1Viewer)) }
                }
                return
            }
            guard magic == GlideHandshake.magic else { completion(.failure(GlideHandshake.HandshakeError.badMagic(v1: false))); return }
            readExactly(GlideHandshake.clientPreambleSize - 4) { [self] res in
                guard case .success(let rest) = res else { if case .failure(let e) = res { completion(.failure(e)) }; return }
                let preamble = magic + rest
                readFrame(.trial) { [self] res in
                    guard case .success(let msg1) = res else { if case .failure(let e) = res { completion(.failure(e)) }; return }
                    let (status, flags) = admission()
                    if status != GlideHandshake.statusOK {
                        writeRaw(GlideHandshake.hostPreamble(status: status)) { _ in completion(.failure(HandshakeFailure.refused(status))) }
                        return
                    }
                    let host: GlideHandshake.Host
                    do {
                        host = try GlideHandshake.Host(identity: identity, preamble: preamble, msg1: msg1)
                    } catch GlideHandshake.HandshakeError.status(_, let st) {
                        writeRaw(GlideHandshake.hostPreamble(status: st)) { _ in completion(.failure(HandshakeFailure.refused(st))) }
                        return
                    } catch { completion(.failure(error)); return }
                    guard let selection = host.selection else {
                        sendHostReply(host, flags: flags, completion: completion)
                        return
                    }
                    writeRaw(selection) { [self] error in
                        if let error { completion(.failure(error)); return }
                        readFrame(.hybridFirst) { [self] result in
                            do {
                                try host.readHybridMsg1(result.get())
                                var current = flags
                                if let refreshFlags {
                                    guard let fresh = refreshFlags() else {
                                        completion(.failure(HandshakeFailure.refused(GlideHandshake.statusPaused)))
                                        return
                                    }
                                    current = fresh
                                }
                                sendHostReply(host, flags: current, completion: completion)
                            } catch { completion(.failure(error)) }
                        }
                    }
                }
            }
        }
    }

    private func sendHostReply(_ host: GlideHandshake.Host, flags: UInt8,
                               completion: @escaping (Result<HostAccepted, Error>) -> Void) {
        let flight: Data
        let offer: UInt8 = host.version == 3 && proofs.signer?.key(for: localX) != nil ? flags | 2 : flags
        do { flight = try host.writeMsg2(flags: offer) } catch { completion(.failure(error)); return }
        // Measure the same final round trip in either revision. Session owns the absolute deadline.
        let sentAt = clock()
        writeRaw(flight) { [self] error in
            if let error { completion(.failure(error)); return }
            readFrame { [self] result in
                do {
                    let rtt = UInt64(min(max(clock() - sentAt, 0), 2) * 1e6)
                    let (key, info) = try host.readMsg3(result.get())
                    let est = try host.finish()
                    let expectsProof = try proofs.validate && IdentityProof.negotiated(version: host.version, host: offer, viewer: info.flags)
                    if proofs.signer != nil { identityPeer = key }
                    handshakeVersion = host.version
                    sendCipher = RecordCipher(key: est.sendKey)
                    recvCipher = RecordCipher(key: est.recvKey)
                    completion(.success(HostAccepted(viewerKey: key, info: info, hostNonce: host.nonce, handshakeHash: est.handshakeHash, rttUs: rtt, expectsProof: expectsProof)))
                } catch { completion(.failure(error)) }
            }
        }
    }

    /// Only after the host has checked trust, policy and capacity. Do not
    /// open a settings file for strangers or while waiting for a slot.
    package func startReceivingProof(_ accepted: HostAccepted) {
        do {
            try expectProof(exchange(accepted.handshakeHash, peer: accepted.viewerKey, host: true), from: .viewer)
            startReceiving()
        } catch { close(error) }
    }

    /// Result of the viewer side of the handshake (msg3 already sent).
    public struct ViewerConnected {
        public let hostKey: Data
        public let hostInfo: GlideHandshake.HostInfo
        public let viewerNonce: Data
        public let handshakeHash: Data
        /// msg3 asked to pair: expect PairReveal next.
        public let pairing: Bool
    }

    public enum ViewerFailure: Error, CustomStringConvertible {
        case hostKeyChanged(pinned: Data, presented: Data)
        /// The host closed without answering (a v1 host does that).
        case hostIsV1
        /// The viewer would have asked to pair, but msg2 says the host's pairing window is closed:
        /// closed before msg3 (only with `requireOpenPairingWindow`, PROTOCOL.md §2.3 rule 1).
        case hostPairingClosed(hostKey: Data)
        public var description: String {
            switch self {
            case let .hostKeyChanged(p, n): return "host key changed: pinned \(GlideHandshake.fingerprint(p)), presented \(GlideHandshake.fingerprint(n))"
            case .hostIsV1: return "host closed the connection without answering (still Glide v1?)"
            case .hostPairingClosed: return "not paired, and the host's pairing window is closed"
            }
        }
    }

    /// Viewer (initiator) side, for glide-probe and glide-viewer. Aborts before msg3 if `pinned`
    /// doesn't match, and (with `requireOpenPairingWindow`) when it would ask to pair while msg2
    /// says the host's pairing window is closed. `known`: the keys pinned under any address (`Pins`).
    /// `proved` is called before msg3, and only for the pinned key: msg3 follows when its argument is called.
    public func performHandshake(identity: Curve25519.KeyAgreement.PrivateKey, proofs: SessionProofs = .off, name: String, pinned: Data?, requestPairing: Bool = false,
                                 requireOpenPairingWindow: Bool = false, known: Set<Data> = [], proved: ((@escaping () -> Void) -> Void)? = nil,
                                 completion: @escaping (Result<ViewerConnected, Error>) -> Void) {
        configureProofs(proofs, localKey: identity.publicKey.rawRepresentation, deadline: clock() + 5)
        let v = GlideHandshake.Viewer(identity: identity, name: name)
        readHostReply(v) { [self] result in
            do {
                let (key, info) = try result.get()
                if proofs.validate { _ = try IdentityProof.negotiated(version: info.version, host: info.flags, viewer: 0) }
                let verdict = judgeHost(key, pinned: pinned, known: known, pairAsked: requestPairing)
                if verdict == .refused { completion(.failure(ViewerFailure.hostKeyChanged(pinned: pinned ?? Data(), presented: key))); return }
                let pairing = verdict == .pair
                if pairing && requireOpenPairingWindow && !info.pairingOpen {
                    completion(.failure(ViewerFailure.hostPairingClosed(hostKey: key))); return
                }
                let goOn = { [self] in
                    do {
                        var flags: UInt8 = pairing ? GlideHandshake.viewerFlagPairRequest : 0
                        if let signer = proofs.signer {
                            flags = try IdentityProof.response(version: info.version, host: info.flags, pairing: pairing,
                                                               available: signer.key(for: localX) != nil)
                        }
                        if flags & 2 != 0 { try allowViewerProofTime() }
                        let third = try v.writeMsg3(flags: flags)
                        let est = try v.finish()
                        writeRaw(third) { [self] error in
                            if let error { completion(.failure(error)); return }
                            if proofs.signer != nil { identityPeer = key }
                            handshakeVersion = info.version
                            sendCipher = RecordCipher(key: est.sendKey)
                            recvCipher = RecordCipher(key: est.recvKey)
                            if flags & 2 != 0 {
                                let proof = exchange(est.handshakeHash, peer: key, host: false)
                                do {
                                    let first = try proof.make(.viewer)
                                    proofAnnounced = true
                                    try expectProof(proof, from: .host(viewerHash: first.hash))
                                    send(first.frame)
                                } catch { completion(.failure(error)); return }
                            }
                            if pairing { sendLock.withLock { viewerPairing = .reveal } }
                            completion(.success(ViewerConnected(hostKey: key, hostInfo: info, viewerNonce: v.nonce, handshakeHash: est.handshakeHash, pairing: pairing)))
                        }
                    } catch { completion(.failure(error)) }
                }
                if let proved, pinned != nil { proved(goOn) } else { goOn() }
            } catch { completion(.failure(error)) }
        }
    }

    private func readHostReply(_ viewer: GlideHandshake.Viewer,
                               completion: @escaping (Result<(key: Data, info: GlideHandshake.HostInfo), Error>) -> Void) {
        writeRaw(viewer.firstFlight()) { [self] error in
            // An immediate hangup can reach the send or the read first. Both
            // mean the host closed before we received a selection.
            if error != nil { completion(.failure(ViewerFailure.hostIsV1)); return }
            readExactly(GlideHandshake.hostPreambleSize) { [self] result in
                guard case .success(let pre) = result else { completion(.failure(ViewerFailure.hostIsV1)); return }
                let first: Data?
                do { first = try viewer.readSelection(pre) } catch { completion(.failure(error)); return }
                sendLock.withLock { answered = true }
                guard let version = viewer.selectedVersion else { completion(.failure(GlideHandshake.HandshakeError.versionMismatch)); return }
                let readSecond = { [self] in
                    readFrame(.second(version)) { result in
                        completion(Result { try viewer.readMsg2(result.get(), preambleVersion: version) })
                    }
                }
                if let first {
                    writeRaw(first) { error in
                        if let error { completion(.failure(error)); return }
                        readSecond()
                    }
                } else {
                    readSecond()
                }
            }
        }
    }

    // MARK: Records

    /// Called under sendLock. End this connection before incrementing the counter would overflow.
    private func sendingCipher() -> RecordCipher? {
        guard let c = sendCipher, !closed, !finishing else { return nil }
        guard c.counter < UInt64.max else {
            queue.async { [self] in close(WireError.closed) }
            return nil
        }
        return c
    }

    /// Encrypts and sends one message. Thread-safe; ordering is preserved.
    public func send(_ plaintext: Data, completion: ((Error?) -> Void)? = nil) {
        sendLock.lock()
        guard let c = sendingCipher() else { sendLock.unlock(); completion?(WireError.closed); return }
        if viewerPairing == .confirmation, plaintext == ClientMessage.pairConfirm(true).encoded {
            viewerPairing = .result
        }
        let (header, body) = c.sealParts(plaintext)
        addInFlight(header.count + body.count)
        // connection.batch + send preserve call order; keep under sendLock so counter order == wire order.
        connection.batch {
            sendPieces(header: header, body: body, final: false, completion: completion)
        }
        sendLock.unlock()
    }

    /// Hands one sealed record to the stack: the header, then the body in `sendPiece` pieces, each
    /// counted out of `inFlight` (and as send progress) once processed. `completion` runs after the
    /// last piece. `final` marks the last piece as the end of the stream (TCP FIN).
    private func sendPieces(header: Data, body: Data, final: Bool, completion: ((Error?) -> Void)?) {
        let headerCount = header.count
        connection.send(content: header, completion: .contentProcessed { [weak self] _ in self?.sendProgressed(headerCount) })
        var start = body.startIndex
        repeat {
            let end = min(start + Self.sendPiece, body.endIndex)
            let piece = body[start..<end]
            let n = piece.count
            let last = end == body.endIndex
            let done: NWConnection.SendCompletion = .contentProcessed { [weak self] err in
                self?.sendProgressed(n)
                if last { completion?(err) }
            }
            if last && final {
                connection.send(content: piece, contentContext: .finalMessage, isComplete: true, completion: done)
            } else {
                connection.send(content: piece, completion: done)
            }
            start = end
        } while start < body.endIndex
    }

    private static let drainCap = 64 * 1024

    /// Default bound on how long `sendFinal`'s record may wait to be handed to the stack (a peer
    /// that stopped reading with the socket buffer full); matches the Windows host's write timeout.
    public static let finalSendTimeout: TimeInterval = 5

    /// Sends one final record, half-closes the write side (TCP FIN), and drains unread peer data
    /// briefly so closing doesn't turn into a TCP reset that discards the reply before the peer
    /// reads it (matching the Windows host's `close_gracefully`). Calls `onDone` on `queue` once
    /// the peer closes, sending fails, the drain limit is hit, or `drainTimeout` elapses after the
    /// record went out. Whatever happens, the channel closes (and `onDone` runs) no later than
    /// `sendTimeout + drainTimeout` from now: a peer that never reads can't hold it open.
    public func sendFinal(_ plaintext: Data, drainTimeout: TimeInterval = 0.5, sendTimeout: TimeInterval = SecureChannel.finalSendTimeout,
                          onDone: @escaping () -> Void) {
        sendLock.lock()
        guard let c = sendingCipher() else {
            sendLock.unlock()
            queue.async(execute: onDone)
            return
        }
        finishing = true
        identitySession = nil
        onFinish = onDone
        // Absolute deadline: `.contentProcessed` never fires while the peer leaves the socket
        // buffer full, so the drain timer below might never be armed. close() is idempotent.
        queue.asyncAfter(deadline: .now() + sendTimeout + drainTimeout) { [weak self] in
            guard let self, !self.isClosed else { return }
            self.close()
        }
        let (header, body) = c.sealParts(plaintext)
        addInFlight(header.count + body.count)
        connection.batch {
            sendPieces(header: header, body: body, final: true) { [weak self] err in
                guard let self else { return }
                self.queue.async { [weak self] in
                    guard let self, !self.isClosed else { return }
                    if let err { self.close(err); return }
                    if !self.receiving { self.drainRaw(remaining: Self.drainCap) }
                    self.queue.asyncAfter(deadline: .now() + drainTimeout) { [weak self] in
                        guard let self, !self.isClosed else { return }
                        self.close()
                    }
                }
            }
        }
        sendLock.unlock()
    }

    private var isClosed: Bool { sendLock.lock(); defer { sendLock.unlock() }; return closed }
    private var isFinishing: Bool { sendLock.lock(); defer { sendLock.unlock() }; return finishing }

    /// Starts the receive loop. Each decrypted plaintext is delivered to `onMessage`.
    public func startReceiving() {
        receiving = true
        noteReceiveProgress()
        readRecord()
    }

    private func drainRaw(remaining: Int) {
        guard !isClosed else { return }
        guard remaining > 0 else { close(); return }
        let chunk = min(remaining, 4096)
        connection.receive(minimumIncompleteLength: 1, maximumLength: chunk) { [weak self] data, _, isComplete, error in
            guard let self, !self.isClosed else { return }
            if let error { self.close(error); return }
            if isComplete { self.close(); return }
            self.drainRaw(remaining: remaining - max(data?.count ?? 0, 1))
        }
    }

    /// A refusal can arrive at any point, including while a prompt is on screen.
    /// Deliver it to the viewer, then close without reading another reply.
    private func pairingRefused(_ plaintext: Data) throws -> Bool {
        let reply = try HostMessage.decode(plaintext)
        return try sendLock.withLock {
            switch reply {
            case .pairReveal where viewerPairing == .reveal:
                viewerPairing = .confirmation
            case .authResult(.ok) where viewerPairing == .result:
                viewerPairing = nil
            case let .authResult(code) where code != .ok:
                return true
            default:
                throw WireError.malformed("unexpected pairing reply")
            }
            return false
        }
    }

    /// A proof is a channel record. Consume it here before scheduling another
    /// header read, even when both records arrived in a single TCP write.
    func deliver(_ pt: Data, pairing: Bool, reply: (Data) -> Void) throws {
        if let (proof, sender) = expectedProof {
            try proof.checkTime()
            expectedProof = nil
            if let refusal = try sender.refusal(pt) {
                proofRefusal = refusal
                onMessage?(pt)
                close()
                return
            }
            let hash = try proof.receive(pt, from: sender)
            identityCheck = proof.outcome
            exchangedProofs = true
            if case .viewer = sender {
                guard stillAdmitted() else { throw ProofExchange.Failure.unpaired }
                reply(try proof.make(.host(viewerHash: hash)).frame)
            }
            return
        }
        if viewerProofEnd != nil {
            guard clock() < proofDeadline else { throw ProofReadError.timedOut }
            sendLock.withLock { viewerProofEnd = nil }
        }
        if proofs.validate { try IdentityProof.checkOrder(pt) }
        let refused = try pairing && pairingRefused(pt)
        onMessage?(pt)
        if refused { close() }
    }

    func checkRecordLength(_ len: Int, limit: Int) throws {
        try checkProofRead()
        try expectedProof?.1.checkLength(len)
        guard len >= 17, len <= limit else { throw WireError.recordTooLarge(len) }
    }

    private func readRecord() {
        if isFinishing { drainRaw(remaining: Self.drainCap); return }
        readRecordBytes(4) { [self] res in
            guard case .success(let hdr) = res else { if case .failure(let e) = res { close(e) }; return }
            let (ending, pairing) = sendLock.withLock { (finishing, viewerPairing) }
            if ending { drainRaw(remaining: Self.drainCap); return }
            let len = hdr.withUnsafeBytes { Int(UInt32(littleEndian: $0.loadUnaligned(as: UInt32.self))) }
            let limit = min(maxRecordBytes, pairing?.maxRecord ?? RecordCipher.maxRecord)
            do { try checkRecordLength(len, limit: limit) } catch { close(error); return }
            readRecordBytes(len) { [self] res in
                switch res {
                case .failure(let e): close(e)
                case .success(let body):
                    if isFinishing { drainRaw(remaining: Self.drainCap); return }
                    do {
                        guard let rc = recvCipher else { throw WireError.closed }
                        try deliver(rc.open(body), pairing: pairing != nil) { send($0) }
                        if !isClosed { readRecord() }
                    } catch { close(error) }
                }
            }
        }
    }

    public func close(_ error: Error? = nil) {
        sendLock.lock()
        let was = closed
        closed = true
        identitySession = nil
        let finish = onFinish
        onFinish = nil
        sendLock.unlock()
        guard !was else { return }
        connection.cancel()
        onClose?(error)
        if let finish { queue.async(execute: finish) }
    }
}
