import AVFoundation
import GlideKit
import UIKit

/// The sound of all sessions, with what iOS says about it (`SharedAudio`).
@MainActor
final class AppSound {
    static let shared = AppSound()
    private var links: [UUID: SessionLink] = [:]
    private var later: DispatchWorkItem?
    private lazy var audio = SharedAudio(activate: { Self.activate($0) }, restart: { [weak self] in self?.links.values.forEach { $0.restartSound() } }, retry: { [weak self] in self?.retry() })

    private init() {
        let n = NotificationCenter.default
        n.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: .main) { [weak self] n in
            let kind = (n.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt).flatMap { AVAudioSession.InterruptionType(rawValue: $0) }
            MainActor.assumeIsolated { if kind == .began { self?.audio.taken() } else { self?.audio.over() } }
        }
        n.addObserver(forName: AVAudioSession.mediaServicesWereResetNotification, object: nil, queue: .main) { [weak self] _ in MainActor.assumeIsolated { self?.audio.reset() } }
        n.addObserver(forName: UIScene.didActivateNotification, object: nil, queue: .main) { [weak self] _ in MainActor.assumeIsolated { self?.audio.over() } }
    }

    /// nil = this session is silent now.
    func plays(_ id: UUID, _ link: SessionLink?) {
        links[id] = link
        audio.use(id, link != nil)
    }

    private func retry() {
        later?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.audio.again() }
        later = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 3, execute: w)
    }

    /// Sound plays next to other apps' sound, also with the ringer off: it was asked for by connecting.
    private static func activate(_ on: Bool) -> Bool {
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
