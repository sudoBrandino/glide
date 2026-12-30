import AVFoundation
import GlideKit

/// The sound of all sessions, with what iOS says about it (`SharedAudio`).
@MainActor
final class AppSound {
    static let shared = AppSound()
    private var links: [UUID: SessionLink] = [:]
    private var later: DispatchWorkItem?
    private var route: DispatchWorkItem?
    // The system may wait for the audio device. Keep that wait off the UI thread,
    // and finish each request before a later mute or reconnect changes the session.
    private static let sessionQueue = DispatchQueue(label: "dev.getglide.ios.audio-session", qos: .userInitiated)
    private lazy var audio = SharedAudio(activate: { on, done in
        Self.sessionQueue.async {
            let success = Self.activate(on)
            DispatchQueue.main.async { done(success) }
        }
    }, output: { [weak self] id, action in
        self?.links[id]?.setSoundOutput(action)
    }, retry: { [weak self] in self?.retry() })

    private init() {
        let n = NotificationCenter.default
        _ = n.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: .main) { [weak self] n in
            MainActor.assumeIsolated { self?.interruption(n) }
        }
        _ = n.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: .main) { [weak self] n in
            MainActor.assumeIsolated { self?.routeChanged(n) }
        }
        _ = n.addObserver(forName: AVAudioSession.mediaServicesWereLostNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.route?.cancel(); self?.audio.lost() }
        }
        _ = n.addObserver(forName: AVAudioSession.mediaServicesWereResetNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.route?.cancel(); self?.audio.reset() }
        }
    }

    /// A temporary loss of sound must not discard an outstanding interruption.
    func suspend(_ id: UUID) { audio.suspend(id) }

    /// nil = this session ended or was muted.
    func plays(_ id: UUID, _ link: SessionLink?) {
        if let link { links[id] = link }
        audio.use(id, link != nil)
        if link == nil { links[id] = nil }
        if links.isEmpty { later?.cancel(); route?.cancel() }
    }

    private func interruption(_ n: Notification) {
        guard let raw = n.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
              let kind = AVAudioSession.InterruptionType(rawValue: raw) else { return }
        switch kind {
        case .began:
            route?.cancel()
            audio.taken()
        case .ended:
            let options = n.userInfo?[AVAudioSessionInterruptionOptionKey] as? UInt ?? 0
            audio.over(resume: AVAudioSession.InterruptionOptions(rawValue: options).contains(.shouldResume))
        @unknown default: break
        }
    }

    private func routeChanged(_ n: Notification) {
        guard !links.isEmpty, let raw = n.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt,
              let reason = AVAudioSession.RouteChangeReason(rawValue: raw) else { return }
        switch reason {
        case .oldDeviceUnavailable:
            let previous = n.userInfo?[AVAudioSessionRouteChangePreviousRouteKey] as? AVAudioSessionRouteDescription
            let privatePorts: Set<AVAudioSession.Port> = [.headphones, .bluetoothA2DP, .bluetoothHFP, .bluetoothLE, .usbAudio]
            if previous?.outputs.contains(where: { privatePorts.contains($0.portType) }) == true,
               !AVAudioSession.sharedInstance().currentRoute.outputs.contains(where: { privatePorts.contains($0.portType) }) {
                route?.cancel()
                return audio.mute()
            }
        case .noSuitableRouteForCategory:
            route?.cancel()
            return audio.routeUnavailable()
        case .newDeviceAvailable, .override, .wakeFromSleep, .routeConfigurationChange:
            break
        default: return // Includes the category change we make when activating.
        }

        // One Bluetooth switch can report several changes before the hardware settles.
        route?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.audio.routeChanged() }
        route = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15, execute: w)
    }

    private func retry() {
        later?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.audio.again() }
        later = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 3, execute: w)
    }

    /// Sound plays next to other apps' sound, also with the ringer off: it was asked for by connecting.
    nonisolated private static func activate(_ on: Bool) -> Bool {
        let a = AVAudioSession.sharedInstance()
        do {
            if on { try a.setCategory(.playback, mode: .default, options: [.mixWithOthers]) }
            try a.setActive(on, options: on ? [] : [.notifyOthersOnDeactivation])
            return true
        } catch {
            viewerLog("audio session: \(error)")
            return false
        }
    }
}
