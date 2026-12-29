import Foundation

/// The PCs whose protected part (the broker, docs/PROTOCOL.md §10) this Mac was set up with, and the
/// failed attempts to pair. In a file of its own, `secure-screens.json`, and on purpose not in the
/// paired computers of viewer.json: pairing a PC again replaces its entry there. A program on the PC
/// can change Glide's ordinary key and so bring that about. If the broker's key went with it, the
/// viewer would expect no broker any more and show a false lock screen as normal video. So only
/// *Forget* removes it.
public struct SecureScreensStore: Codable, Equatable, Sendable, ConfigKeys {
    public struct PC: Codable, Equatable, Sendable {
        /// The broker's public key, 64 hex characters.
        public var broker: String
        /// The PC's ordinary keys (§2.3), 64 hex characters each.
        public var pcKeys: Set<String>
        /// The addresses that it was reached under (`ViewerTarget.pinKey`).
        public var addresses: Set<String>
        /// When it was set up (ISO 8601 UTC).
        public var since: String
        /// What it was called then. For the lock frame: the ordinary Glide there can say another name at any time.
        public var name: String?
        /// For the lock frame too: `SecureWords`. Only this Mac knows them.
        public var words: String?

        var brokerKey: Data? { Data(hex: broker).flatMap { $0.count == 32 ? $0 : nil } }
    }

    /// The broker's key can't be read.
    public struct Damaged: Error, Equatable { public init() {} }

    public static var knownKeys: Set<String> { keys(CodingKeys.self) }
    enum CodingKeys: String, CodingKey, CaseIterable { case pcs, attempts }

    public private(set) var pcs: [PC] = []
    /// By the PC's ordinary key: an attacker can change the broker's with every attempt. *Forget*
    /// doesn't touch them.
    private var attempts: [String: SecurePairingLimit] = [:]

    public init() {}

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        pcs = try c.decodeIfPresent([PC].self, forKey: .pcs) ?? []
        attempts = try c.decodeIfPresent([String: SecurePairingLimit].self, forKey: .attempts) ?? [:]
        // An entry that can't be read must not look like a PC that was never set up.
        guard pcs.allSatisfy({ $0.brokerKey != nil }) else { throw Damaged() }
    }

    /// By its ordinary key, which the session has just proved. If that key is new, by the address: the
    /// same PC with another key, or another PC. Both still expect the stored broker until *Forget*.
    private func index(_ pcKey: Data, _ address: String) -> Int? {
        pcs.firstIndex { $0.pcKeys.contains(pcKey.hex) } ?? pcs.firstIndex { $0.addresses.contains(address) }
    }

    /// The stored key of this PC's broker; nil if it was never set up, or forgotten.
    public func broker(pcKey: Data, address: String) -> Data? { index(pcKey, address).flatMap { pcs[$0].brokerKey } }

    /// What the PC with this broker was called at its set-up.
    public func name(broker: Data) -> String? { pcs.first { $0.broker == broker.hex }?.name }

    /// The two words that this Mac chose for it.
    public func words(broker: Data) -> String? { pcs.first { $0.broker == broker.hex }?.words }

    /// A pairing was confirmed here.
    public mutating func setUp(_ broker: Data, pcKey: Data, address: String, name: String, at date: Date) {
        var pc = PC(broker: broker.hex, pcKeys: [], addresses: [], since: ViewerConfig.timestamp(date))
        if let i = index(pcKey, address), pcs[i].broker == broker.hex { pc = pcs.remove(at: i) }
        pc.name = SecureScreensText.short(name)
        // The same ones again for the same PC: the person knows them.
        pc.words = pc.words ?? SecureWords.pick()
        remove(pcKey, address)
        pcs.append(pc)
        seen(broker, pcKey: pcKey, address: address)
    }

    /// The stored broker answered in this session, so this key and address belong to that PC. Returns
    /// whether anything changed. Never call it before the inner connection is running.
    @discardableResult
    public mutating func seen(_ broker: Data, pcKey: Data, address: String) -> Bool {
        guard let i = pcs.firstIndex(where: { $0.broker == broker.hex }) else { return false }
        let before = self
        for j in pcs.indices where j != i {
            pcs[j].pcKeys.remove(pcKey.hex)
            pcs[j].addresses.remove(address)
        }
        pcs[i].pcKeys.insert(pcKey.hex)
        pcs[i].addresses.insert(address)
        pcs.removeAll { $0.pcKeys.isEmpty && $0.addresses.isEmpty }
        return self != before
    }

    /// *Forget*. Returns whether there was anything. A PC that was only found by its address may be
    /// another one: then the first one keeps its entry, without this address.
    @discardableResult
    public mutating func forget(pcKey: Data, address: String) -> Bool {
        let before = self
        remove(pcKey, address)
        return self != before
    }

    private mutating func remove(_ pcKey: Data, _ address: String) {
        pcs.removeAll { $0.pcKeys.contains(pcKey.hex) }
        for i in pcs.indices { pcs[i].addresses.remove(address) }
    }

    public func limit(pcKey: Data) -> SecurePairingLimit { attempts[pcKey.hex] ?? SecurePairingLimit() }

    public mutating func setLimit(_ l: SecurePairingLimit, pcKey: Data) {
        attempts[pcKey.hex] = l == SecurePairingLimit() ? nil : l
    }
}
