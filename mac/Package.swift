// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "Glide",
    platforms: [.macOS(.v15)],
    products: [
        .executable(name: "glide-host", targets: ["glide-host"]),
        .executable(name: "glide-probe", targets: ["glide-probe"]),
    ],
    targets: [
        .target(name: "CGlideMLKEM", path: "Sources/GlideCore/CGlideMLKEM", sources: ["GlideMLKEM.c"],
                cSettings: [.headerSearchPath("mlkem")],
                linkerSettings: [.linkedFramework("Security", .when(platforms: [.macOS]))]),
        .target(name: "CGlideMLDSA", path: "Sources/GlideCore/CGlideMLDSA", sources: ["GlideMLDSA.c"],
                cSettings: [.headerSearchPath("mldsa")],
                linkerSettings: [.linkedFramework("Security")]),
        .target(name: "GlideCore", dependencies: ["CGlideMLKEM", "CGlideMLDSA"],
                exclude: ["CGlideMLKEM", "CGlideMLDSA"]),
        // Objective-C shim for the private CGVirtualDisplay classes (runtime lookup, no private
        // symbols linked; docs/VIRTUAL_DISPLAY.md). Builds with the Command Line Tools.
        .target(name: "CGlideVirtualDisplay",
                cSettings: [.unsafeFlags(["-fobjc-arc-exceptions"])],
                linkerSettings: [.linkedFramework("CoreGraphics"), .linkedFramework("Foundation")]),
        // Glide.app's one executable (docs/design/ONE_APP.md): the computer list and viewer sessions
        // (Sources/glide-host/Viewer) and, while "Allow this computer to be controlled" is on, the
        // host. The app bundle names it Glide, with glide-host and glide-viewer as symlinks to it.
        .executableTarget(name: "glide-host", dependencies: ["GlideCore", "CGlideVirtualDisplay"],
                          linkerSettings: [.linkedFramework("AVFoundation"), .linkedFramework("VideoToolbox"), .linkedFramework("Carbon")]),
        .executableTarget(name: "glide-probe", dependencies: ["GlideCore"]),
        .executableTarget(name: "glide-selftest", dependencies: ["GlideCore"]),
        // Unit tests for glide-host internals (TileDiff, Annex-B packing, cursor hashing, dial backoff).
        .testTarget(name: "GlideHostTests", dependencies: ["glide-host"], exclude: ["Streams"]),  // read by path
    ],
    swiftLanguageModes: [.v5]
)
