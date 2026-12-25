import CryptoKit
import Foundation
import GlideCore
import GlideKit
import SwiftUI
import UIKit

/// The saved computers and what the app remembers.
@MainActor
final class AppModel: ObservableObject {
    static let shared = AppModel()

    @Published private(set) var computers: [SavedConnection] = []
    @Published private(set) var paired: Set<String> = []
    /// Entries that are the same computer as another one: its name.
    @Published private(set) var twins: [String: String] = [:]
    /// The file or the Keychain can't be read, or something wasn't saved.
    @Published var problem: String?

    let store = ComputerStore(directory: FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("Glide", isDirectory: true))
    let words = DeviceWords(device: UIDevice.current.userInterfaceIdiom == .pad ? "iPad" : "iPhone")

    private init() { reload() }

    func reload() {
        do {
            let c = try store.load()
            // Favorites first, then the one used last.
            computers = c.connections.sorted {
                $0.favorite != $1.favorite ? $0.favorite : ($0.lastConnected ?? "", $1.name.lowercased()) > ($1.lastConnected ?? "", $0.name.lowercased())
            }
            paired = Set(c.pinnedHosts.keys)
            twins = c.connections.reduce(into: [:]) { t, s in t[s.id] = c.twin(of: s)?.name }
        } catch { problem = "The saved computers can't be read. \(ConfigFile.describe(error))" }
    }

    func isPaired(_ c: SavedConnection) -> Bool { c.target.map { paired.contains($0.pinKey) } ?? false }

    /// The entry to connect with; nil = it couldn't be saved.
    func add(_ c: SavedConnection, announced: Bool) -> SavedConnection? {
        switch store.add(c, announced: announced) {
        case let .success(c): reload(); return c
        case let .failure(e): report(e); return nil
        }
    }
    func save(_ c: SavedConnection) { report(store.save(c)) }
    func remove(_ c: SavedConnection) { report(store.remove(id: c.id)) }
    func combine(_ c: SavedConnection) { report(store.update { $0.combine(id: c.id) }) }
    func unpair(_ c: SavedConnection) { if let t = c.target { report(store.update { $0.forget(t) }) } }
    func setFavorite(_ c: SavedConnection, _ on: Bool) {
        report(store.update { cfg in if let i = cfg.connections.firstIndex(where: { $0.id == c.id }) { cfg.connections[i].favorite = on } })
    }

    private func report(_ e: Error?) {
        if let e { problem = "That couldn't be saved. \(ConfigFile.describe(e))" }
        reload()
    }

    /// nil = it can't start; `problem` says why.
    func session(for c: SavedConnection) -> SessionModel? {
        guard let target = c.target else { problem = "“\(c.address)” isn't an address."; return nil }
        do {
            let me = try Identity.load()
            let setup = SessionLink.Setup(target: target, connectionID: c.id, label: c.name, identity: me, deviceName: Preferences.deviceName, words: words,
                                          host: c.system ?? .unknown, maxFps: UIScreen.main.maximumFramesPerSecond, muted: Preferences.muted)
            return SessionModel(setup, store: store)
        } catch {
            problem = error.localizedDescription
            return nil
        }
    }
}

/// What the user chose, and what the app remembers for them.
enum Preferences {
    private static var d: UserDefaults { .standard }
    static let nameKey = "deviceName", swapKey = "swapCommandAndControl"

    static func register() { d.register(defaults: [swapKey: true]) }

    @MainActor static var deviceName: String {
        let n = (d.string(forKey: nameKey) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return n.isEmpty ? UIDevice.current.name : String(n.prefix(64))
    }

    /// A phone starts as a trackpad: a finger covers too much of a small picture.
    @MainActor static var touchMode: TouchMode {
        get { d.string(forKey: "touchMode").flatMap(TouchMode.init) ?? (UIDevice.current.userInterfaceIdiom == .pad ? .direct : .trackpad) }
        set { d.set(newValue.rawValue, forKey: "touchMode") }
    }
    static var swap: Bool { d.bool(forKey: swapKey) }
    static var muted: Bool {
        get { d.bool(forKey: "muted") }
        set { d.set(newValue, forKey: "muted") }
    }
    /// "Letters go as on a US keyboard…" was said.
    static var usLettersSaid: Bool {
        get { d.bool(forKey: "usLettersSaid") }
        set { d.set(newValue, forKey: "usLettersSaid") }
    }
    /// Where the session's button is, 0...1 of the screen.
    static var button: CGPoint {
        get { CGPoint(x: d.object(forKey: "buttonX") as? Double ?? 0, y: d.object(forKey: "buttonY") as? Double ?? 0.5) }
        set { d.set(Double(newValue.x), forKey: "buttonX"); d.set(Double(newValue.y), forKey: "buttonY") }
    }
    static var hintShown: Bool {
        get { d.bool(forKey: "hintShown") }
        set { d.set(newValue, forKey: "hintShown") }
    }
}
