import CryptoKit
import Foundation
import GlideCore
import GlideKit
import Network
import SwiftUI
import UIKit

/// The saved computers and what the app remembers.
@MainActor
final class AppModel: ObservableObject {
    static let shared = AppModel()

    /// In the list's order.
    @Published private(set) var computers: [SavedConnection] = []
    /// Entries that are the same computer as another one: its name.
    @Published private(set) var twins: [String: String] = [:]
    /// Entries whose computer didn't answer the last time somebody wanted it. Nothing else finds that out: a computer
    /// takes a connection that only looks for a failed one, and then keeps this device waiting (PROTOCOL.md §2.5).
    @Published private(set) var silent: Set<String> = []
    /// By the computer's key.
    @Published private var pictures: [Data: UIImage] = [:]
    /// The file or the Keychain can't be read, or something wasn't saved.
    @Published var problem: String?

    let store: ComputerStore
    let words = DeviceWords(device: UIDevice.current.userInterfaceIdiom == .pad ? "iPad" : "iPhone")
    /// What came from other computers.
    let received: ReceivedFiles
    private let kept: KeptPictures
    private var streaming: Set<UUID> = []
    private var config = ViewerConfig()
    private let network = NWPathMonitor()
    private var watch = NetworkWatch()

    private init() {
        let folder = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("Glide", isDirectory: true)
        store = ComputerStore(directory: folder)
        kept = KeptPictures(directory: folder)
        received = ReceivedFiles(directory: folder)
        do { try received.prepare() } catch { viewerLog("the folder for received files: \(ConfigFile.describe(error))") }
        // What an app that ended in the middle of a transfer left.
        Unfinished.shared.start(own: folder)
        DispatchQueue.global(qos: .utility).async { DropFolder.clean() }
        reload()
        network.pathUpdateHandler = { [weak self] p in
            let online = p.status == .satisfied, ways = p.availableInterfaces.map(\.name)
            // Its queue is the main one.
            MainActor.assumeIsolated {
                // From here another computer may answer.
                if let self, self.watch.step(online: online, ways: ways) != .none { self.silent = [] }
            }
        }
        network.start(queue: .main)
    }

    func reload() {
        do {
            config = try store.load()
            computers = config.listed
            twins = config.connections.reduce(into: [:]) { t, s in t[s.id] = config.twin(of: s)?.name }
        } catch {
            problem = "The saved computers can't be read. \(ConfigFile.describe(error))"
            return
        }
        // A picture goes with the key of its computer, and all of them with the switch.
        do { try kept.tidy(wanted: Preferences.keepsPicture, config) } catch { viewerLog("old pictures: \(ConfigFile.describe(error))") }
        pictures = (Preferences.keepsPicture ? config.listedKeys : []).reduce(into: [:]) { p, k in p[k] = pictures[k] ?? kept.picture(of: k).flatMap { UIImage(data: $0) } }
    }

    func key(_ c: SavedConnection) -> Data? { c.target.flatMap(config.pinnedKey) }
    func isPaired(_ c: SavedConnection) -> Bool { key(c) != nil }
    /// The server through which the computer said it can be reached. Only its name: the link has a key in it.
    func meetingPoint(_ c: SavedConnection) -> String? { c.target.flatMap { config.pinnedHosts[$0.pinKey]?.away }.flatMap { AwayLink($0)?.name } }
    func savedAddresses(_ c: SavedConnection, draft: ComputerDraft) -> SavedAddresses? { SavedAddresses(for: c, draft: draft, in: config) }
    func picture(_ c: SavedConnection) -> UIImage? { key(c).flatMap { pictures[$0] } }
    var showsPictures: Bool { !pictures.isEmpty }

    /// The device doesn't lock itself while a session runs in any window.
    func streams(_ id: UUID, _ on: Bool) {
        if on { streaming.insert(id) } else { streaming.remove(id) }
        UIApplication.shared.isIdleTimerDisabled = !streaming.isEmpty
    }

    func isSaved(_ f: NearbyList.Found) -> Bool { f.saved(in: config) != nil }

    /// The picture of a session that ends, if it may be kept now.
    func keep(_ jpeg: Data, of key: Data) {
        do {
            if try kept.save(jpeg, of: key, wanted: Preferences.keepsPicture, store.load()) { pictures[key] = UIImage(data: jpeg) }
        } catch { viewerLog("the picture wasn't kept: \(ConfigFile.describe(error))") }
    }

    /// How it goes with the computer that a session is for.
    func tried(_ id: String, _ s: LinkState) {
        let isSilent: Bool
        switch s.trouble {
        case .silent, .refused, .mute, .away: isSilent = true
        case nil where s.phase == .streaming: isSilent = false
        default: return
        }
        if isSilent != silent.contains(id) { if isSilent { silent.insert(id) } else { silent.remove(id) } }
    }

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
            let maxFps = Preferences.frameRate.request(screen: UIScreen.main.maximumFramesPerSecond)
            var setup = SessionLink.Setup(target: target, connectionID: c.id, label: c.name, identity: me, deviceName: Preferences.deviceName, words: words,
                                          host: c.system ?? .unknown, maxFps: maxFps, muted: Preferences.muted)
            setup.downloads = received.folder
            return SessionModel(setup, store: store, kept: picture(c))
        } catch {
            problem = error.localizedDescription
            return nil
        }
    }
}

/// What the user chose, and what the app remembers for them.
enum Preferences {
    private static var d: UserDefaults { .standard }
    static let nameKey = "deviceName", swapKey = "swapCommandAndControl", keepKey = "keepLastPicture", controllersKey = "gameControllers"
    static let frameRateKey = "maxFrameRate"

    static func register() { d.register(defaults: [swapKey: true, keepKey: true, controllersKey: true]) }

    @MainActor static var deviceName: String {
        let n = (d.string(forKey: nameKey) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return n.isEmpty ? UIDevice.current.name : String(n.prefix(64))
    }

    /// What this device starts with. On a phone a finger covers too much of a small picture to move things under it.
    @MainActor static var ownMode: TouchMode { UIDevice.current.userInterfaceIdiom == .pad ? .direct : .pointer }
    @MainActor static var touchMode: TouchMode {
        get { d.string(forKey: "touchMode").flatMap(TouchMode.init) ?? ownMode }
        set { if newValue == ownMode { d.removeObject(forKey: "touchMode") } else { d.set(newValue.rawValue, forKey: "touchMode") } }
    }
    static var swap: Bool { d.bool(forKey: swapKey) }
    static var keepsPicture: Bool { d.bool(forKey: keepKey) }
    static var frameRate: FrameRateLimit { FrameRateLimit(rawValue: d.integer(forKey: frameRateKey)) ?? .display }
    /// This device's game controllers work on the computers it controls.
    static var controllers: Bool { d.bool(forKey: controllersKey) }
    static var muted: Bool {
        get { d.bool(forKey: "muted") }
        set { d.set(newValue, forKey: "muted") }
    }
    /// "Letters go as on a US keyboard…" was said.
    static var usLettersSaid: Bool {
        get { d.bool(forKey: "usLettersSaid") }
        set { d.set(newValue, forKey: "usLettersSaid") }
    }
    /// Only an explicit menu choice changes the next session's framing.
    @MainActor static var fillHeight: Bool? {
        get { UIDevice.current.userInterfaceIdiom == .pad ? (d.object(forKey: "fillHeight") as? Bool ?? true) : nil }
        set { d.set(newValue, forKey: "fillHeight") }
    }
    /// Where the session's bar is.
    @MainActor static var handle: EdgeHandle {
        get { EdgeHandle(isRight: d.object(forKey: "handleRight") as? Bool ?? (UIDevice.current.userInterfaceIdiom != .pad), y: d.object(forKey: "handleY") as? Double ?? 0.7) }
        set { d.set(newValue.isRight, forKey: "handleRight"); d.set(Double(newValue.y), forKey: "handleY") }
    }
    /// The bar was open at the first session, and slid into its handle.
    static var barShown: Bool {
        get { d.bool(forKey: "barShown") }
        set { d.set(newValue, forKey: "barShown") }
    }
}
