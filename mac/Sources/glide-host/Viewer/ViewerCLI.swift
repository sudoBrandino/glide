import AppKit
import CryptoKit
import Foundation
import GlideCore

// `glide-viewer`: Glide.app started under its viewer name (a symlink to the app's binary in
// Contents/MacOS; Homebrew links it). Control a computer running Glide from this Mac
// (docs/WINDOWS_HOST.md). The Mac is the viewer: Noise initiator, writes first
// (docs/PROTOCOL.md §0–3).
//
// Usage:
//   glide-viewer                      open Glide (the computer list; never connects on its own)
//   glide-viewer NAME|HOST[:PORT]     connect (a saved connection's name, or an address; port 7421)
//     --pair                          ask to pair even if the host key is already pinned
//     --no-remap                      send Command/Control/Option as they are (default: Command ->
//                                     Control, Control -> Windows, Option -> Alt)
//     --fullscreen                    start in full screen (Settings can make it the default)
//   glide-viewer --forget HOST[:PORT] forget that computer (unpair on this Mac), at every address it was reached at
//
// When Glide is already running, the connection opens in that app (one process: the running
// app gets the request over its control socket) and this command exits.
//
// Files: ~/Library/Application Support/Glide/viewer.json (connections, pinnedHosts,
// remapModifiers, startFullScreen) and viewer-key (this Mac's identity, 64 hex chars, mode 0600).
// First connection to a computer: start pairing in Glide there. This Mac shows a 6-digit code: type it
// there (Windows, Linux) or compare it (Mac). With Accessibility permission, system shortcuts (⌘Tab, ⌘Space) go to the PC
// while the session window is focused.
// Session shortcuts are never sent to the PC: ⌃⌥⇧Q disconnect, ⌃⌥⇧F full screen, ⌃⌥⇧K release
// the keyboard, ⌃⌥⇧D reconnect, ⌃⌥⇧Space session menu (docs/WINDOWS_HOST.md).

/// What `glide-viewer` was asked to do. Codable: a second launch hands it to the running app.
struct ViewerOptions: Codable, Equatable {
    var target: String?
    var pair = false
    var noRemap = false
    var fullscreen = false
    var tailscale = false
    var noTailscale = false
    var forget: String?

    /// The control-socket line that hands these options to the running Glide: "open-viewer "
    /// and base64 JSON (one line, no spaces in the payload).
    var command: String? {
        (try? JSONEncoder().encode(self)).map { "open-viewer " + $0.base64EncodedString() }
    }

    /// Parses `command`; nil for any other line or a payload that doesn't decode.
    init?(command line: String) {
        guard line.hasPrefix("open-viewer "), let d = Data(base64Encoded: String(line.dropFirst("open-viewer ".count))),
              let o = try? JSONDecoder().decode(ViewerOptions.self, from: d) else { return nil }
        self = o
    }

    init(target: String? = nil) { self.target = target }
}

enum ViewerCLI {
    static func usage() -> Never {
        print("""
        usage: glide-viewer [NAME|HOST[:PORT]] [--pair] [--no-remap] [--fullscreen] [--tailscale] [--no-tailscale]
               glide-viewer --tailscale             (list discovered Tailscale peers and exit)
               glide-viewer --forget HOST[:PORT]
               glide-viewer --version
        glide-viewer is Glide.app under its viewer name; `glide-host --help` lists the rest.
        """)
        exit(2)
    }

    static func parse(_ argv: [String]) -> ViewerOptions {
        var o = ViewerOptions()
        var i = 0
        while i < argv.count {
            let a = argv[i]
            switch a {
            case "--pair": o.pair = true
            case "--no-remap": o.noRemap = true
            case "--fullscreen": o.fullscreen = true
            case "--tailscale": o.tailscale = true
            case "--no-tailscale": o.noTailscale = true
            case "--version", "-V": print(GlideVersion.banner("glide-viewer")); exit(0)
            case "--forget":
                guard i + 1 < argv.count else { usage() }
                i += 1
                o.forget = argv[i]
            case "-h", "--help": usage()
            default:
                // -NSDocumentRevisionsDebugMode etc. from Xcode: ignore AppKit's own arguments.
                if a.hasPrefix("-NS") || a.hasPrefix("-Apple") { i += 2; continue }
                if a.hasPrefix("-") || o.target != nil { print("unexpected argument: \(a)"); usage() }
                o.target = a
            }
            i += 1
        }
        return o
    }

    /// The viewer's command-line part, before the app starts: checks the viewer's files, runs
    /// `--forget` and `--tailscale` (both exit) and returns the options for the app.
    static func run(_ argv: [String]) -> ViewerOptions {
        let options = parse(argv)
        prepareFiles()
        let loaded: ViewerConfig
        do { loaded = try ViewerStore.load() } catch {
            print("error: \(error)\nFix or move the file (it may hold pinned host keys).")
            exit(1)
        }
        if let f = options.forget {
            guard let r = loaded.resolve(f) else { print("not a saved connection or HOST[:PORT]: \(f)"); exit(2) }
            var had = false
            if let e = ViewerStore.update({ had = $0.forget(r.target) }) { print("error: \(e)"); exit(1) }
            print(had ? "forgot the host key pinned for \(r.target.pinKey), at every address of that computer" : "no host key was pinned for \(r.target.pinKey)")
            exit(0)
        }
        if let t = options.target, loaded.resolve(t) == nil {
            print("not a saved connection or HOST[:PORT]: \(t)")
            exit(2)
        }
        // `--tailscale` alone: list the tailnet's Windows computers (after the policy is read: with
        // LAN mode off there is nothing to list). A command the user typed, so user CLI paths count.
        if options.tailscale && options.target == nil {
            let identity = loadIdentity()
            ManagedViewer.shared.prepare(identity: identity)
            if let why = ManagedViewer.shared.lanBlockedReason {
                print("LAN connections are \(why), and Tailscale connections with them.")
            } else {
                let probe = Tailscale.probe(allowUserPaths: true)
                print(Tailscale.formatStatusReport(probe: probe) { loaded.pinnedKey(for: $0) != nil }, terminator: "")
            }
            exit(0)
        }
        return options
    }

    /// The folder holds this Mac's viewer key and the pinned host keys: it must be this user's and
    /// private. Files an older build wrote 0644 become 0600.
    static func prepareFiles() {
        do { try ConfigFile.secureDirectory(ViewerPaths.directory) } catch {
            print("error: \(error)")
            exit(1)
        }
        for f in [ViewerPaths.config, ViewerPaths.key] { ConfigFile.tighten(f) }
    }

    /// This Mac's viewer key (viewer-key), created on first use. Not the host key: pins on other
    /// computers refer to each separately (docs/design/ONE_APP.md, Migration).
    static func loadIdentity() -> Curve25519.KeyAgreement.PrivateKey {
        do {
            var created = false
            let key = try ViewerIdentity.loadOrCreate { created = true }
            let x = key.publicKey.rawRepresentation
            SessionSigner.viewer.prepare(x: x, new: created, log: viewerLog) {
                try OwnSigningKey.file(beside: ViewerPaths.key, role: .viewer, xPublic: x)
            }
            return key
        } catch {
            print("error: \(error)")
            exit(1)
        }
    }
}
