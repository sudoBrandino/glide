import Foundation

/// Which keys this viewer trusts, all in one place (docs/PROTOCOL.md §2.3). A pin is kept under an address, but it
/// stands for the computer: a computer that proves a key pinned under any address is a known one, and is
/// forgotten under all of them at once. Only a computer in the list is known: nobody could unpair another one. Mirrors the Rust viewer's `pins`.
public enum Pins {
    public enum Verdict: Equatable, Sendable {
        /// The key pinned for this address.
        case paired
        /// No key is pinned for this address, and this one is pinned under another.
        case known
        /// Only with the code on both screens.
        case pair
        /// Another key than the pinned one. Nothing more is sent.
        case refused
    }

    /// What to do with the key that a computer has just proved. `pinned`: the one for this address. `known`:
    /// `ViewerConfig.knownKeys`. `pairAsked`: the person, or the computer itself, wants to pair again.
    public static func judge(_ proved: Data, pinned: Data?, known: Set<Data>, pairAsked: Bool) -> Verdict {
        if let pinned, pinned != proved { return .refused }
        if pairAsked { return .pair }
        return pinned != nil ? .paired : known.contains(proved) ? .known : .pair
    }
}

extension ViewerConfig {
    /// Every key pinned by this viewer.
    public var pairedKeys: Set<Data> { Set(pinnedHosts.values.compactMap(\.keyData)) }

    /// The keys that need no pairing at `t`, if nothing is pinned there: those of the computers in the list, and the
    /// one that the entry for `t` led to before its address was changed. A key without an entry (one that an older
    /// version left behind, or of a computer that was never saved) counts at its own address only.
    public func knownKeys(for t: ViewerTarget) -> Set<Data> {
        let moved = connections.filter { $0.target?.pinKey == t.pinKey }.compactMap { $0.movedFrom.flatMap { pinnedHosts[$0]?.keyData } }
        return Set(connections.compactMap { $0.target.flatMap(pinnedKey) } + moved)
    }

    /// The addresses (`ViewerTarget.pinKey`) under which this key is pinned.
    func places(of key: Data) -> [String] { pinnedHosts.filter { $0.value.keyData == key }.keys.sorted() }

    /// The other addresses under which the computer of `t` is known, each with the port it answered on.
    public func otherAddresses(of t: ViewerTarget) -> [ViewerTarget] {
        guard let key = pinnedKey(for: t) else { return [] }
        // `listen:PORT`: there it was the computer that connected.
        return places(of: key).filter { $0 != t.pinKey && !$0.hasPrefix("listen:") }.compactMap { k in
            ViewerTarget.parse(k).map { ViewerTarget(host: $0.host, port: pinnedHosts[k]?.port ?? $0.port) }
        }
    }

    /// `t` proved `key`, which is pinned under another address: from now on it is pinned here as well, with all that is
    /// known about the computer. `port`: the one it answered on. Returns its name; nil = the key isn't pinned, and nothing changes.
    @discardableResult
    public mutating func recognize(_ t: ViewerTarget, key: Data, port: UInt16? = nil) -> String? {
        guard pinnedHosts[t.pinKey]?.keyData == nil else { return nil }
        // The one it was paired under first.
        let all = places(of: key)
        guard let from = all.min(by: { pinnedHosts[$0]!.paired < pinnedHosts[$1]!.paired }), var p = pinnedHosts[from] else { return nil }
        let name = connections.first { c in [c.target?.pinKey, c.movedFrom].contains { $0.map(all.contains) ?? false } }?.name ?? p.name
        (p.foundAt, p.port) = (nil, port)
        pinnedHosts[t.pinKey] = p
        wake[t.pinKey] = wake[from]
        lastDisplays[t.pinKey] = lastDisplays[t.pinKey] ?? lastDisplays[from]
        allDisplays[t.pinKey] = allDisplays[t.pinKey] ?? allDisplays[from]
        settle()
        return name
    }

    /// Forgets the computer pinned for `t`: its key under every address, and what was kept with it. Returns whether
    /// there was one.
    @discardableResult
    public mutating func forget(_ t: ViewerTarget) -> Bool {
        let all = pinnedKey(for: t).map(places) ?? []
        for k in all + [t.pinKey] { drop(k) }
        return !all.isEmpty
    }

    /// `t` isn't in the list any more. Its computer is forgotten if no other entry is the same one, else only
    /// this address of it. Returns whether the computer was forgotten.
    @discardableResult
    public mutating func forgetUnused(_ t: ViewerTarget) -> Bool {
        guard !connections.contains(where: { $0.target?.pinKey == t.pinKey }) else { return false }
        if let key = pinnedKey(for: t), connections.contains(where: { $0.target.flatMap(pinnedKey) == key }) {
            drop(t.pinKey)
            return false
        }
        return forget(t)
    }

    /// The same for a removed entry, also if its address was changed and nothing has answered at the new one.
    @discardableResult
    public mutating func forgetUnused(_ c: SavedConnection) -> Bool {
        let there = c.target.map { forgetUnused($0) } ?? false
        return c.movedFrom.flatMap { ViewerTarget.parse($0) }.map { forgetUnused($0) } ?? false || there
    }

    /// Changes the entry at `i`. With a new address, the computer it led to stays known there until one has answered.
    public mutating func change(_ i: Int, _ edit: (inout SavedConnection) -> Void) {
        let old = connections[i]
        edit(&connections[i])
        connections[i].movedFrom = old.movedFrom
        if let t = old.target, t.pinKey != connections[i].target?.pinKey, pinnedKey(for: t) != nil { connections[i].movedFrom = t.pinKey }
        settle()
    }

    /// An entry whose address was changed leads to a paired computer again. If that is another one than before, the one
    /// from before is forgotten, unless another entry is that computer.
    mutating func settle() {
        for i in connections.indices {
            guard let from = connections[i].movedFrom, let key = connections[i].target.flatMap(pinnedKey) else { continue }
            connections[i].movedFrom = nil
            if pinnedHosts[from]?.keyData != key, let t = ViewerTarget.parse(from) { forgetUnused(t) }
        }
    }

    private mutating func drop(_ pinKey: String) {
        for i in connections.indices where connections[i].movedFrom == pinKey { connections[i].movedFrom = nil }
        pinnedHosts[pinKey] = nil
        wake[pinKey] = nil
        lastDisplays[pinKey] = nil
        allDisplays[pinKey] = nil
    }

    // MARK: One entry for one computer

    /// Another saved entry for the computer of `c`: the list offers to keep only one.
    public func twin(of c: SavedConnection) -> SavedConnection? {
        guard let t = c.target, let key = pinnedKey(for: t) else { return nil }
        return connections.first { $0.id != c.id && $0.target.flatMap(pinnedKey) == key }
    }

    /// Takes the entry `id` out of the list and keeps its address as another way to the same computer. Does nothing
    /// if it has no twin.
    @discardableResult
    public mutating func combine(id: String) -> Bool {
        guard let c = connections.first(where: { $0.id == id }), let other = twin(of: c), let i = connections.firstIndex(where: { $0.id == other.id }) else { return false }
        connections[i].favorite = connections[i].favorite || c.favorite
        connections[i].system = connections[i].system ?? c.system
        connections[i].lastConnected = [connections[i].lastConnected, c.lastConnected].compactMap { $0 }.max()
        remove(id: id)
        return true
    }
}
