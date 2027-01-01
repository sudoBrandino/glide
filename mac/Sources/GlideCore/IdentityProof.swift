import CryptoKit
import Foundation

/// §2.8. The switch controls key loading as well as both sides of negotiation.
private let learnSessionIdentities = true

/// A load or signing failure sticks for this process, including later connections
/// that reuse the same X key. Never make a replacement key on an error.
package final class SessionSigner: @unchecked Sendable {
    package static let host = SessionSigner(enabled: learnSessionIdentities)
    package static let viewer = SessionSigner(enabled: learnSessionIdentities)

    package let enabled: Bool
    private let lock = NSLock()
    private var loaded: (x: Data, key: GlideMLDSA65, digest: Data)?
    private var failed = false
    var unavailable: Bool { lock.withLock { failed } }
    let details = IdentityDetails()

    let sign: (GlideMLDSA65, Data, Data) throws -> Data

    let observe: ((SessionProofs.Work) -> Void)?

    init(enabled: Bool, observe: ((SessionProofs.Work) -> Void)? = nil,
         sign: @escaping (GlideMLDSA65, Data, Data) throws -> Data) {
        self.observe = observe
        self.enabled = enabled
        self.sign = sign
    }

    package convenience init(enabled: Bool) {
        self.init(enabled: enabled) { try $0.sign($1, context: $2) }
    }

    package func prepare(x: Data, new: Bool, log: (String) -> Void, load: () throws -> OwnSigningKey) {
        guard enabled else { return }
        lock.withLock {
            guard !failed, loaded?.x != x else { return }
            do {
                let own = try load()
                loaded = (x, own.key, Data(SHA256.hash(data: own.publicKey)))
                if !new && own.how == .created { log("identity: created a signing key for an existing device key") }
            } catch {
                failed = true
                log("identity: signing key unavailable until restart")
            }
        }
    }

    func key(for x: Data) -> (x: Data, key: GlideMLDSA65, digest: Data)? {
        lock.withLock { !failed && loaded?.x == x ? loaded : nil }
    }

    func disable() { lock.withLock { failed = true } }
}

/// Set by the creator of a connection, independently of the address and TCP direction.
public struct SessionProofs {
    public static let managed = SessionProofs(validate: learnSessionIdentities)
    public static let off = SessionProofs()
    private(set) var validate = false
    private(set) var signer: SessionSigner?
    var snapshot: ((Data) throws -> PeerSnapshot)?
    var log: (String) -> Void = { _ in }
    enum Work { case hash, verify, save, signAndSelfCheck }
    var observe: ((Work) -> Void)?

    package static func ordinary<C: IdentityConfig>(_ signer: SessionSigner, config: C.Type, url: URL,
                                                   paired: @escaping (C, Data) -> Bool,
                                                   log: @escaping (String) -> Void) -> Self {
        guard signer.enabled else { return .off }
        return Self(validate: true, signer: signer, snapshot: { try C.snapshot(for: $0, at: url, paired: paired) }, log: log, observe: signer.observe)
    }

    package static func viewer(_ target: ViewerTarget, at url: URL, signer: SessionSigner = .viewer, log: @escaping (String) -> Void) -> Self {
        ordinary(signer, config: ViewerConfig.self, url: url, paired: { config, key in
            config.pinnedKey(for: target) == key
        }, log: log)
    }

    /// Once msg3 committed to a proof, trying another route without it would
    /// silently downgrade the same attempt. Wait for the normal reconnect.
    package static func signingFailure(_ error: Error) -> String? {
        guard case ProofExchange.Failure.signing = error else { return nil }
        return "Glide couldn’t sign this connection. Signing is off until restart."
    }

    #if os(iOS)
    public static func prepareViewer(x: Data, new: Bool, log: (String) -> Void) {
        SessionSigner.viewer.prepare(x: x, new: new, log: log) { try OwnSigningKey.keychain(xPublic: x) }
    }
    #endif
}

struct IdentityProof {
    static let kind: UInt8 = 0x0b
    static let bodyBytes = 2 + GlideMLDSA65.publicKeySize + GlideMLDSA65.signatureSize + 16

    static func negotiated(version: UInt16, host: UInt8, viewer: UInt8) throws -> Bool {
        guard version == 3 || (host & 6 == 0 && viewer & 2 == 0),
              host & 6 != 4, viewer & 2 == 0 || (viewer & 1 == 0 && host & 2 != 0)
        else { throw WireError.malformed("identity flags") }
        return viewer & 2 != 0
    }

    static func response(version: UInt16, host: UInt8, pairing: Bool, available: Bool) throws -> UInt8 {
        _ = try negotiated(version: version, host: host, viewer: 0)
        return pairing ? 1 : (available ? host & 2 : 0)
    }

    enum Sender {
        case viewer
        case host(viewerHash: Data)

        var context: Data {
            switch self {
            case .viewer: return Data("glide identity v1 viewer".utf8)
            case .host: return Data("glide identity v1 host".utf8)
            }
        }

        func checkLength(_ n: Int) throws {
            if case .host = self, n == 18 { return }
            guard n == bodyBytes else { throw WireError.malformed("identity proof length") }
        }

        func refusal(_ frame: Data) throws -> AuthCode? {
            guard case .host = self, frame.first == 8 else { return nil }
            guard frame.count == 2, let raw = frame.last, let code = AuthCode(rawValue: raw), code != .ok else {
                throw WireError.malformed("expected proof or refusal")
            }
            return code
        }

        func content(_ transcript: Data, hash: Data, flags: UInt8) -> Data {
            switch self {
            case .viewer: return transcript + hash + Data(count: 32) + Data([flags])
            case let .host(viewer): return transcript + viewer + hash + Data([flags])
            }
        }
    }

    static func checkOrder(_ frame: Data) throws {
        if frame.first == kind { throw WireError.malformed("unexpected identity proof") }
    }

    let flags: UInt8
    let key: Data
    let hash: Data
    let signature: Data

    init(_ frame: Data) throws {
        guard frame.count == Self.bodyBytes - 16, frame.first == Self.kind else {
            throw WireError.malformed("expected identity proof")
        }
        flags = frame[frame.startIndex + 1]
        key = frame.dropFirst(2).prefix(GlideMLDSA65.publicKeySize)
        hash = Data(SHA256.hash(data: key))
        signature = frame.suffix(GlideMLDSA65.signatureSize)
    }

    func valid(_ sender: Sender, transcript: Data) -> Bool {
        GlideMLDSA65.verify(publicKey: key, message: sender.content(transcript, hash: hash, flags: flags),
                            context: sender.context, signature: signature)
    }
}

/// Lives only through the proof flight. Run synchronously in the connection's
/// existing slot. Never enqueue a check or write that can outlive the session.
final class ProofExchange {
    enum Failure: Error { case expired, signing, unpaired }
    let route: SessionProofs
    let ownX: Data
    private let peer: PeerSnapshot?
    private let peerX: Data
    private(set) var outcome = IdentityDetails.Outcome.one
    let transcript: Data
    let active: () -> Bool

    init(route: SessionProofs, h: Data, viewer: Data, host: Data, localHost: Bool, active: @escaping () -> Bool) {
        self.route = route
        peerX = localHost ? viewer : host
        ownX = localHost ? host : viewer
        transcript = h + viewer + host
        self.active = active
        // Capture the pairing before waiting on the network. The open file
        // identifies this pairing even if the same X key is paired again.
        do {
            let snapshot = active() ? try route.snapshot?(localHost ? viewer : host) : nil
            if let snapshot, !snapshot.paired {
                route.log("identity: pairing missing from settings, skipping learning")
                peer = nil
            } else {
                peer = snapshot
            }
        } catch {
            route.log("identity: cannot read peer entry, skipping learning")
            peer = nil
        }
    }

    func checkTime() throws {
        guard active() else {
            route.log("identity: no time left for proof")
            throw Failure.expired
        }
    }

    func make(_ sender: IdentityProof.Sender) throws -> (frame: Data, hash: Data) {
        try checkTime()
        let result: (Data, Data)
        do {
            guard let signer = route.signer, let own = signer.key(for: ownX) else { throw Failure.signing }
            let hash = own.digest
            // The C signer verifies its own randomized signature before returning.
            route.observe?(.signAndSelfCheck)
            let signature = try signer.sign(own.key, sender.content(transcript, hash: hash, flags: 0), sender.context)
            result = (Data([IdentityProof.kind, 0]) + own.key.publicKey + signature, hash)
        } catch {
            route.signer?.disable()
            route.log("identity: signing failed after announcing proof, disabled until restart")
            throw Failure.signing
        }
        try checkTime()
        return result
    }

    /// Even an invalid viewer signature leaves the viewer's public key hash
    /// in the host's signed content. Only a valid first key is remembered.
    func receive(_ frame: Data, from sender: IdentityProof.Sender) throws -> Data {
        try checkTime()
        let proof = try IdentityProof(frame)
        route.observe?(.hash)
        func valid() -> Bool {
            route.observe?(.verify)
            return proof.valid(sender, transcript: transcript)
        }
        try checkTime()
        var problem: IdentityDetails.Problem?
        outcome = .one
        if let saved = peer?.entry, saved.mldsa65 != proof.hash {
            problem = .changed(saved: saved.mldsa65)
            route.log("identity: signing key changed, keeping saved key")
        } else if !valid() {
            route.log("identity: invalid signature, ignoring proof")
        } else if peer?.entry != nil {
            outcome = .both
        } else if let peer {
            try checkTime()
            do {
                route.observe?(.save)
                if try peer.save(proof.hash, active) {
                    outcome = .saved
                } else {
                    problem = .unsaved("settings busy or pairing changed")
                    route.log("identity: settings busy or pairing changed, skipped save")
                }
            } catch {
                problem = .unsaved("could not write settings")
                route.log("identity: could not save signing key")
            }
        } else {
            problem = .unsaved("pairing or settings unavailable")
        }
        try checkTime()
        if outcome != .one || problem != nil { route.signer?.details.record(problem, for: peerX) }
        return proof.hash
    }
}
