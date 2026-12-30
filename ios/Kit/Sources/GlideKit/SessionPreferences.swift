import Foundation
import GlideCore

/// Settings and the session menu share these keys. A new session reads the latest choices.
public struct SessionPreferences {
    public static let resolutionKey = "streamResolution", frameRateKey = "maxFrameRate", udpKey = "udpVideo"
    public static let touchKey = "touchMode", mutedKey = "muted", fillKey = "fillHeight"

    private let defaults: UserDefaults
    private let isPad: Bool

    public init(isPad: Bool, defaults: UserDefaults = .standard) {
        self.isPad = isPad
        self.defaults = defaults
    }

    public var defaultMode: TouchMode { isPad ? .direct : .pointer }
    public var touchMode: TouchMode {
        get { defaults.string(forKey: Self.touchKey).flatMap(TouchMode.init(rawValue:)) ?? defaultMode }
        nonmutating set { defaults.set(newValue.rawValue, forKey: Self.touchKey) }
    }

    public var muted: Bool {
        get { defaults.bool(forKey: Self.mutedKey) }
        nonmutating set { defaults.set(newValue, forKey: Self.mutedKey) }
    }

    /// Only iPad windows offer Fill height. Phones choose their framing on rotation.
    public var fillHeight: Bool? {
        get { isPad ? (defaults.object(forKey: Self.fillKey) as? Bool ?? true) : nil }
        nonmutating set { if isPad { defaults.set(newValue, forKey: Self.fillKey) } }
    }

    public func apply(to setup: inout SessionLink.Setup, screenFps: Int) {
        setup.resolution = defaults.string(forKey: Self.resolutionKey).flatMap(StreamResolution.init(rawValue:)) ?? .display
        let rate = FrameRateLimit(rawValue: defaults.integer(forKey: Self.frameRateKey)) ?? .display
        setup.maxFps = rate.request(screen: screenFps)
        setup.udp = defaults.object(forKey: Self.udpKey) as? Bool ?? true
        setup.muted = muted
    }
}
