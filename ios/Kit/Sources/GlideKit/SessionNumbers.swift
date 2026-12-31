import Foundation
import GlideCore

/// The main picture in “Show the numbers”. The request belongs to this session, even if Settings has changed.
public struct SessionNumbers {
    public let actual: String
    public let requested: String
    public let video: String
    public let received: String?
    public let route: String?
    public let roundTrip: String
    public let decode: String

    public init(_ stats: SessionStats) {
        func ms(_ value: Double?) -> String {
            guard let value, value.isFinite, value >= 0 else { return "Unknown" }
            return String(format: "%.1f ms", value)
        }
        roundTrip = ms(stats.rttMs)
        decode = ms(stats.rates.decodeMs)
        received = stats.streamBytes.map(FileOffers.byteText)
        switch stats.away {
        case nil: route = nil
        case .direct: route = "Direct"
        case .relayed: route = "Through the server"
        }

        let limit = stats.maxFps > 0 ? "Up to \(stats.maxFps) fps" : "Unknown limit"
        let (w, h) = stats.view
        requested = w > 0 && h > 0 ? "\(limit) · \(w)×\(h)" : limit

        guard let config = stats.video else {
            actual = "Unknown"
            video = "Unknown"
            return
        }
        // SessionLink's first sample has no interval. A measured interval with traffic but no frames is real zero fps.
        let rates = stats.rates
        let measured = rates != SessionRates()
        let fps = measured && rates.fps.isFinite && rates.fps >= 0 ? String(format: "%.1f fps", rates.fps) : "Unknown fps"
        let size = config.width > 0 && config.height > 0 ? "\(config.width)×\(config.height)" : "Unknown resolution"
        actual = "\(fps) · \(size)"

        let transport = stats.udp ? "UDP" : "TCP"
        let codec = config.codec == .hevc ? "HEVC" : "H.264"
        let chroma = config.chroma == .yuv444 ? "4:4:4" : "4:2:0"
        let speed = measured && rates.mbps.isFinite && rates.mbps >= 0 ? String(format: " · %.1f Mbps", rates.mbps) : ""
        video = "\(transport)\(speed) · \(codec) \(chroma)"
    }

    public static func decodeAdvice(for stats: SessionStats, state: LinkState) -> String? {
        // Compare with the time between the pictures that arrive ("Actual"), at most the requested rate, as the
        // Mac viewer does. A film at 24 fps leaves more time than the limit of 60 it runs under, and a lower
        // limit wouldn't change it. Only continuous motion counts (docs/LATENCY.md: 20 fps and up): a second with
        // a few single frames says little about the decoder.
        let rates = stats.rates
        guard state.phase == .streaming, state.hasVisibleWindow, state.silence == nil, state.noPicture == nil,
              let video = stats.video, video == state.video, video.width > 0, video.height > 0,
              rates.fps.isFinite, rates.fps >= 20, rates.mbps.isFinite, rates.mbps > 0,
              stats.maxFps > 0, let ms = rates.decodeMs, ms.isFinite,
              ms > 1000 / min(rates.fps, Double(stats.maxFps)) else { return nil }

        let reason = "Slow decode for the actual frame rate."
        // A limit that leaves enough time is always below the actual rate here, so it does lighten the work.
        for limit in [FrameRateLimit.fps60, .fps30] where ms <= 1000 / Double(limit.rawValue) {
            return "\(reason) For your next session, try Settings → Frame rate → \(limit.title)."
        }
        // The lowest choice in Settings. It only helps while both the request and the picture are wider.
        if video.width > 1920, stats.view.w > 1920 {
            return "\(reason) For your next session, try Settings → Resolution → Up to 1920 wide."
        }
        return "\(reason) Try a lower display resolution on the other computer."
    }
}
