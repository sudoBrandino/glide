// swift-tools-version:6.0
import PackageDescription

// The iPhone and iPad app's logic (docs/design/IOS.md) and the part of the Mac app's GlideCore that a viewer
// needs: the same files, through the symbolic link Core/GlideCore. On Linux, for `swift test` only,
// stand-ins replace the Apple modules that part imports (Linux/).
let coreFiles = [
    "AnnexB", "Away/AwayAddress", "Away/AwayCall", "Away/AwayCarrier", "Away/AwayFlow", "Away/AwayKeys", "Away/AwayLine", "Away/AwayLink", "Away/AwayLocal",
    "Away/AwayRanges", "Away/AwaySettings", "Away/AwaySockets", "Away/AwayStun", "Away/AwayTunnel", "Away/AwayWire", "Bytes", "Channel", "Cloud/CloudText", "Cloud/CloudTypes", "Cloud/CloudWebSocket", "Cloud/JSONValue", "ClipboardFormatted", "ClipboardLogic", "ClipboardPNG", "ClipboardTyping", "ConfigFile", "Crypto", "DialPolicy", "DirectWay", "DisplayModePolicy", "Displays", "DropFolder",
    "FileBacklog", "FileBrowser", "FileClipHost", "FileKept", "FileNames", "FilePaste", "FileTransfer", "FileWaits",
    "FindAgain", "GlideMLDSA65", "GlideMLKEM768", "HIDKeymap", "HostInputGate", "IdentityDetails", "IdentityProof", "InputLogic", "JitterBuffer", "KeptClips", "LogText", "MediaRecovery", "Messages", "Nearby", "Noise", "OwnSigningKey", "Pads", "Pairing", "PeerIdentity", "Pins", "Power",
    "SecureInputGate", "SecureLink", "SecureOuter", "SecureScreens", "SecureScreensText", "SecureWire", "SecurityKeys", "SessionLog", "SoundMessages",
    "SessionStats", "StreamLimits", "Streams", "Tailscale", "TouchPen", "Unfinished", "UdpVideo", "UdpVideoReceiver", "UdpViewer", "UpdateWire", "USBDriverIndex", "USBIP", "USBRedirect", "Version", "VideoBacklog", "VideoSendQueue", "ViewSize",
    "ViewerConfig", "ViewerDisplays", "ViewerFiles", "ViewerInput", "ViewerLogic", "ViewerPads", "ViewerPanes", "ViewerPower", "ViewerSessionOverlay", "ViewerShortcuts",
].map { "GlideCore/\($0).swift" } + ["NoCloud.swift"]

#if os(Linux)
let dependencies: [Package.Dependency] = [.package(url: "https://github.com/apple/swift-crypto.git", exact: "4.5.2")]
let standIns = ["CryptoKit", "Network", "DarwinStandIn", "CoreGraphics"]
let core: [Target] = [
    .target(name: "CryptoKit", dependencies: [.product(name: "Crypto", package: "swift-crypto")], path: "Linux/CryptoKit"),
    .target(name: "Network", path: "Linux/Network"),
    .target(name: "DarwinStandIn", path: "Linux/DarwinStandIn"),
    .target(name: "CoreGraphics", path: "Linux/CoreGraphics"),
    .target(name: "GlideCore", dependencies: ["CGlideMLKEM", "CGlideMLDSA"] + standIns.map { .init(stringLiteral: $0) }, path: "Core", sources: coreFiles + ["Linux"],
            swiftSettings: [.unsafeFlags(["-module-alias", "Darwin=DarwinStandIn", "-Xfrontend", "-import-module", "-Xfrontend", "Darwin"])]),
]
#else
let dependencies: [Package.Dependency] = []
let core: [Target] = [.target(name: "GlideCore", dependencies: ["CGlideMLKEM", "CGlideMLDSA"], path: "Core", sources: coreFiles + ["Audio", "OpusCodec", "SoundCodec", "UdpSocket", "ViewerSound"].map { "GlideCore/\($0).swift" })]
#endif

let package = Package(
    name: "GlideKit",
    platforms: [.iOS(.v17), .macOS(.v15)],
    products: [.library(name: "GlideKit", targets: ["GlideKit", "GlideCore"])],
    dependencies: dependencies,
    targets: core + [
        .target(name: "CGlideMLDSA", path: "Core/GlideCore/CGlideMLDSA", sources: ["GlideMLDSA.c"],
                cSettings: [.headerSearchPath("mldsa")],
                linkerSettings: [.linkedFramework("Security", .when(platforms: [.iOS, .macOS]))]),
        .target(name: "CGlideMLKEM", path: "Core/GlideCore/CGlideMLKEM", sources: ["GlideMLKEM.c"],
                cSettings: [.headerSearchPath("mlkem")],
                linkerSettings: [.linkedFramework("Security", .when(platforms: [.iOS, .macOS]))]),
        .target(name: "GlideKit", dependencies: ["GlideCore"]),
        .testTarget(name: "GlideKitTests", dependencies: ["GlideKit"]),
    ],
    swiftLanguageModes: [.v5]
)
