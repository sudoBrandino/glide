import Foundation

/// Only the open channels and recent learning problems live here. A saved key
/// always comes from the settings being displayed, even during a session.
final class IdentityDetails: @unchecked Sendable {
    enum Outcome {
        case one, saved, both

        var sentence: String {
            switch self {
            case .one: "In this session one key was checked"
            case .saved: "The second key was saved in this session"
            case .both: "In this session both keys were checked"
            }
        }
    }

    enum Problem: Equatable {
        case changed(saved: Data)
        case unsaved(String)
    }

    private let lock = NSLock()
    private var problems: [Data: Problem] = [:]
    private var sessions: [(id: UUID, peer: Data, outcome: Outcome, files: Bool)] = []

    func record(_ problem: Problem?, for key: Data) {
        lock.withLock { problems[key] = problem }
    }

    func connected(_ key: Data, outcome: Outcome, files: Bool = false) -> Connection {
        let id = UUID()
        lock.withLock { sessions.append((id, key, outcome, files)) }
        return Connection { [self] in lock.withLock { sessions.removeAll { $0.id == id } } }
    }

    final class Connection {
        private let end: () -> Void
        init(_ end: @escaping () -> Void) { self.end = end }
        deinit { end() }
    }

    func text(for key: Data, name: String, saved: () throws -> PeerIdentity?) -> String {
        let (problem, checks) = lock.withLock {
            (problems[key], sessions.filter { $0.peer == key })
        }
        var lines: [String] = []
        do {
            if let entry = try saved() {
                lines.append("Second key saved. This version of Glide doesn't require it")
                if case .changed(entry.mldsa65) = problem {
                    let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
                    let who = name.isEmpty ? "The other computer" : name
                    lines.append("\(who) showed a different second key than the saved one. Pair it again if you restored or copied it")
                }
            } else {
                lines.append("One key. The second is added by itself once both computers are up to date")
            }
        } catch {
            lines.append("Couldn't read the saved identity")
        }
        if case let .unsaved(reason) = problem {
            lines.append("The last change couldn't be saved: \(reason)")
        }
        for check in checks {
            let kind = check.files ? "Files" : "Screen"
            let prefix = checks.count > 1 ? kind + " · " : ""
            lines.append(prefix + check.outcome.sentence)
        }
        return lines.joined(separator: ". ") + "."
    }
}

extension SessionSigner {
    package var ownProblem: String? {
        enabled && unavailable ? "This computer's second key can't be used." : nil
    }

    package func viewerDetails(_ target: ViewerTarget, at url: URL, name: String = "") -> String? {
        guard enabled else { return nil }
        do {
            guard let config = try ConfigFile.read(ViewerConfig.self, from: url),
                  let key = config.pinnedKey(for: target) else { return nil }
            return details.text(for: key, name: name) { try config.identityKeys.read(key) }
        } catch { return "Couldn't read the saved identity." }
    }

    package func hostDetails<C: IdentityConfig>(_ key: Data, name: String, config: C?) -> String? {
        guard enabled else { return nil }
        guard let config else { return "Couldn't read the saved identity." }
        guard config.pairedKeys.contains(key) else { return nil }
        return details.text(for: key, name: name) { try config.identityKeys.read(key) }
    }
}

extension SessionProofs {
    public static var identityVisible: Bool { SessionSigner.viewer.enabled }
    public static var ownViewerProblem: String? { SessionSigner.viewer.ownProblem }
    public static func viewerDetails(_ target: ViewerTarget, at url: URL, name: String = "") -> String? {
        SessionSigner.viewer.viewerDetails(target, at: url, name: name)
    }
}
