@preconcurrency import AVFoundation
import Foundation
import GlideCore

/// This Mac's microphone, for `ViewerMicrophone` (docs/PROTOCOL.md §14): the one chosen in System Settings →
/// Sound → Input, also when that becomes another one. Open only while a program on the other computer records.
/// Mono at 48 kHz, whatever the microphone has.
final class MicrophoneInput: NSObject, MicrophoneDevice, AVCaptureAudioDataOutputSampleBufferDelegate, @unchecked Sendable {
    /// Without the text for its question in Info.plist, macOS ends an app that wants to listen
    /// (`swift run` has no Info.plist).
    static var usable: Bool { Bundle.main.object(forInfoDictionaryKey: "NSMicrophoneUsageDescription") != nil }

    /// Whether macOS lets Glide listen; the first time it asks the person. Answers on the main thread: nil, or why not.
    static func allowed(_ answer: @escaping (String?) -> Void) {
        let refused = "macOS doesn’t let Glide use the microphone. Allow it in System Settings → Privacy & Security → Microphone."
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: answer(nil)
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .audio) { ok in DispatchQueue.main.async { answer(ok ? nil : refused) } }
        default: answer(refused)
        }
    }

    /// How often to look whether another microphone was chosen, or this one is gone.
    private static let lookEvery: TimeInterval = 2
    /// Another microphone may take a moment to be there when one is unplugged.
    private static let tries = 3

    private let hear: (UInt64, [Float]) -> Void
    private let failed: (String) -> Void
    /// Starting and stopping can take a while.
    private let work = DispatchQueue(label: "glide.viewer.microphone.device", qos: .userInitiated)
    private let samples = DispatchQueue(label: "glide.viewer.microphone.samples", qos: .userInteractive)
    // Only on `work`:
    private var session: AVCaptureSession?
    private var deviceID = ""
    private var timer: DispatchSourceTimer?
    private var failures = 0
    // Only on `samples`:
    private var badFormat = false

    /// Listens from now on. `hear` gets when the first sample was recorded, too.
    init(hear: @escaping (UInt64, [Float]) -> Void, failed: @escaping (String) -> Void) throws {
        self.hear = hear
        self.failed = failed
        super.init()
        try work.sync {
            try start()
            let t = DispatchSource.makeTimerSource(queue: work)
            t.schedule(deadline: .now() + Self.lookEvery, repeating: Self.lookEvery)
            t.setEventHandler { [weak self] in self?.look() }
            t.resume()
            timer = t
        }
    }

    func close() {
        work.sync {
            timer?.cancel()
            timer = nil
            stop()
        }
    }

    // MARK: On `work`

    private func start() throws {
        guard let device = AVCaptureDevice.default(for: .audio) else { throw ViewerMicrophone.Problem("This Mac has no microphone.") }
        let doesntWork = ViewerMicrophone.Problem("This Mac’s microphone doesn’t work.")
        let input: AVCaptureDeviceInput
        do { input = try AVCaptureDeviceInput(device: device) } catch {
            viewerLog("microphone: \(error)")
            throw doesntWork
        }
        let output = AVCaptureAudioDataOutput()
        output.audioSettings = [
            AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: Double(Opus.rate), AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 32, AVLinearPCMIsFloatKey: true, AVLinearPCMIsNonInterleaved: false, AVLinearPCMIsBigEndianKey: false,
        ]
        output.setSampleBufferDelegate(self, queue: samples)
        let s = AVCaptureSession()
        guard s.canAddInput(input), s.canAddOutput(output) else { throw doesntWork }
        s.addInput(input)
        s.addOutput(output)
        s.startRunning()
        guard s.isRunning else {
            output.setSampleBufferDelegate(nil, queue: nil)
            throw doesntWork
        }
        session = s
        deviceID = device.uniqueID
        viewerLog("microphone: listening")
    }

    private func stop() {
        guard let s = session else { return }
        session = nil
        for case let o as AVCaptureAudioDataOutput in s.outputs { o.setSampleBufferDelegate(nil, queue: nil) }
        s.stopRunning()
    }

    private func look() {
        if let s = session, s.isRunning, AVCaptureDevice.default(for: .audio)?.uniqueID == deviceID { return }
        stop()
        do {
            try start()
            failures = 0
        } catch {
            failures += 1
            guard failures >= Self.tries else { return }
            timer?.cancel()
            timer = nil
            failed((error as? ViewerMicrophone.Problem)?.text ?? "This Mac’s microphone doesn’t work.")
        }
    }

    // MARK: On `samples`

    func captureOutput(_ output: AVCaptureOutput, didOutput sb: CMSampleBuffer, from connection: AVCaptureConnection) {
        do {
            let (format, pieces) = try AudioPCM.packetize(sb)
            guard format.sampleRate == Opus.rate, format.channels == 1 else { throw AudioPCMError.unsupported("\(format.sampleRate) Hz, \(format.channels) channels") }
            for p in pieces {
                var s: [Float] = []
                PCM16.append(p.pcm, to: &s)
                hear(p.captureUs, s)
            }
        } catch {
            if !badFormat { viewerLog("microphone: \(error)") }
            badFormat = true
        }
    }
}
