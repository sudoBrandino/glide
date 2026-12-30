import GlideCore

/// What this device remembers for Details. An address here says nothing about whether it answers now.
public struct SavedAddresses: Sendable {
    public let alternatives: [ViewerTarget]
    public let localOnly: Bool

    public init?(for computer: SavedConnection, draft: ComputerDraft, in config: ViewerConfig) {
        // Another window may have changed or removed this entry. Never follow a draft or a movedFrom pin.
        guard draft.address == computer.address, let saved = config.connections.first(where: { $0.id == computer.id }),
              saved.address == computer.address, let target = saved.target, target == computer.target,
              let pin = config.pinnedHosts[target.pinKey], pin.keyData != nil,
              let primary = Self.address(target.dialed(pin.port), paired: true) else { return nil }

        var seen: Set<ViewerTarget> = [primary]
        var others: [ViewerTarget] = []
        func add(_ candidate: ViewerTarget, paired: Bool = false) {
            guard let address = Self.address(candidate, paired: paired), seen.insert(address).inserted else { return }
            others.append(address)
        }

        for other in config.otherAddresses(of: target) { add(other, paired: true) }
        // Include the last private IP even when it comes before the saved address. No DNS or network lookup.
        let cards = config.wakeCards(for: target)
        let found = FindAgain.candidates([], target: target, pin: pin, wakeCards: cards, skipBefore: false)
        for candidate in found.all { add(candidate) }
        // For other kinds of address, the computer's network cards are used only on a matching local network.
        if !FindAgain.isLocalName(target.host) {
            for card in PowerCard.best(cards) where FindAgain.applies(card.ip.description) {
                add(ViewerTarget(host: card.ip.description, port: primary.port))
            }
        }

        localOnly = FindAgain.isLocalName(primary.host) && others.allSatisfy { FindAgain.isLocalName($0.host) }
        guard localOnly || !others.isEmpty else { return nil }
        alternatives = others
    }

    /// Only display numeric addresses and host names. A short name derived from a .local address is a
    /// guess by FindAgain, so show a single label only if the computer was actually paired under it.
    private static func address(_ t: ViewerTarget, paired: Bool) -> ViewerTarget? {
        guard t.port != 0 else { return nil }
        let host = AwayAddress(ip: t.host, port: t.port)?.ipText ?? FindAgain.dnsName(t.host)
            ?? (paired ? FindAgain.bareLocalName(t.host + ".local") : nil)
        return host.map { ViewerTarget(host: $0, port: t.port) }
    }
}
