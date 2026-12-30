import AudioToolbox
import Foundation
import GlideCore

/// Plays one connection's sound on this Mac's current sound output (docs/PROTOCOL.md §3.2). macOS
/// moves it along when another output is chosen, and converts to the output's rate. The output only
/// runs while there is something to hear (`ViewerSound.outputRate`).
final class SoundPlayer: @unchecked Sendable {
    /// Guards `sound` (apart from its buffer) and `changing`. Taken before `lock`, never after it.
    private let state = NSLock()
    private let sound: ViewerSound
    private var changing = false
    /// Guards `sound.buffer` and `running`. The audio thread takes it too: hold it only briefly, and never while
    /// decoding.
    private let lock: UnsafeMutablePointer<os_unfair_lock>
    /// The rate the output runs at; nil = stopped.
    private var running: UInt32?

    /// Starting and stopping the output can take a while.
    private let queue = DispatchQueue(label: "glide.viewer.sound", qos: .userInteractive)
    // Only on `queue`:
    private var unit: AudioUnit?
    private var unitRate: UInt32 = 0
    private var ended = false
    private var lastError = ""

    init(muted: Bool, outputEnabled: Bool = true) {
        let lock = UnsafeMutablePointer<os_unfair_lock>.allocate(capacity: 1)
        lock.initialize(to: os_unfair_lock())
        self.lock = lock
        // To try one codec: GLIDE_AUDIO_CODEC=pcm or opus. Otherwise the connection decides.
        let only: [String: GlideCore.AudioCodec] = ["pcm": .pcmS16, "opus": .opus]
        sound = ViewerSound(muted: muted, outputEnabled: outputEnabled, only: ProcessInfo.processInfo.environment["GLIDE_AUDIO_CODEC"].flatMap { only[$0] }) { body in
            os_unfair_lock_lock(lock)
            body()
            os_unfair_lock_unlock(lock)
        }
    }

    deinit { lock.deallocate() }

    private func locked<T>(_ body: () -> T) -> T {
        os_unfair_lock_lock(lock)
        defer { os_unfair_lock_unlock(lock) }
        return body()
    }

    /// For the iPhone app (`LinkSound`).
    var playsOpus: Bool { ViewerSound.playsOpus }

    /// The other computer sends sound.
    var offered: Bool { state.withLock { sound.offered } }

    /// For the stats overlay and the log; nil while nothing plays.
    var status: SessionStats.Sound? {
        locked {
            guard running != nil else { return nil }
            let s = sound.buffer.stats
            return .playing(bufferMs: sound.buffer.levelMs, dropouts: sound.buffer.underruns, silentMs: s.underrunMs, bridgedMs: s.bridgedMs)
        }
    }

    func caps(_ c: SoundCaps) { state.withLock { sound.caps(c) } }

    /// After a Pong: the codec to ask the other computer for, if that changes.
    func codec(rttMs: Double) -> GlideCore.AudioCodec? {  // (AudioToolbox has one, too)
        let now = hostTimeMicros()
        return state.withLock { sound.codec(rttMs: rttMs, now: now) }
    }

    func config(_ c: AudioConfig) {
        state.withLock { sound.config(c) }
        update()
    }

    func frame(seq: UInt32, captureUs: UInt64, data: Data) {
        let now = hostTimeMicros()
        state.withLock { sound.frame(seq: seq, captureUs: captureUs, data: data, now: now) }
        update()
    }

    func setMuted(_ on: Bool) {
        state.withLock { sound.setMuted(on) }
        update()
    }

    /// Starts or stops the output if that is needed. Also called once a second: nothing arrives
    /// when the other computer goes quiet, and an output that didn't start is tried again.
    func update() {
        let now = hostTimeMicros()
        let needed: Bool = state.withLock {
            guard !changing, sound.outputRate(now: now) != locked({ running }) else { return false }
            changing = true
            return true
        }
        if needed { queue.async { self.apply() } }
    }

    /// Rebuild RemoteIO on the next audible frame, even if the stream's rate hasn't changed.
    func setOutputEnabled(_ on: Bool) {
        state.withLock {
            sound.setOutputEnabled(on)
            changing = true
        }
        queue.async {
            self.close()
            self.apply()
        }
    }

    /// The connection is over. Must be called: until then the output may call into this object.
    func end() {
        queue.async {
            self.ended = true
            self.close()
        }
    }

    private func apply() {
        let now = hostTimeMicros()
        let want = state.withLock { sound.outputRate(now: now) }
        if want == nil || want != unitRate { close() }
        if let want, !ended, unit == nil {
            if let error = open(rate: want) {
                close()
                if error != lastError { viewerLog("sound: \(error)") }
                lastError = error
                // Not again with every frame.
                queue.asyncAfter(deadline: .now() + 1) { self.state.withLock { self.changing = false } }
                return
            }
            lastError = ""
            viewerLog("sound: playing at \(want) Hz")
        }
        state.withLock { changing = false }
    }

    private func close() {
        locked { running = nil }
        guard let u = unit else { return }
        unit = nil
        unitRate = 0
        AudioOutputUnitStop(u)
        AudioComponentInstanceDispose(u)
    }

    /// nil = it runs.
    private func open(rate: UInt32) -> String? {
        #if os(iOS)
        let output = kAudioUnitSubType_RemoteIO
        #else
        let output = kAudioUnitSubType_DefaultOutput
        #endif
        var kind = AudioComponentDescription(componentType: kAudioUnitType_Output, componentSubType: output,
                                             componentManufacturer: kAudioUnitManufacturer_Apple, componentFlags: 0, componentFlagsMask: 0)
        guard let component = AudioComponentFindNext(nil, &kind) else { return "this Mac has no sound output" }
        var new: AudioUnit?
        var st = AudioComponentInstanceNew(component, &new)
        guard st == noErr, let u = new else { return "no sound output (\(st))" }
        unit = u
        unitRate = rate
        var format = AudioStreamBasicDescription(mSampleRate: Double(rate), mFormatID: kAudioFormatLinearPCM,
                                                 mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
                                                 mBytesPerPacket: 8, mFramesPerPacket: 1, mBytesPerFrame: 8, mChannelsPerFrame: 2, mBitsPerChannel: 32, mReserved: 0)
        st = AudioUnitSetProperty(u, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &format, UInt32(MemoryLayout.size(ofValue: format)))
        guard st == noErr else { return "the sound output refused the format (\(st))" }
        var callback = AURenderCallbackStruct(inputProc: { me, _, _, _, frames, data in
            guard let buffer = data?.pointee.mBuffers, let out = buffer.mData else { return noErr }
            let n = min(Int(frames), Int(buffer.mDataByteSize) / 8)
            Unmanaged<SoundPlayer>.fromOpaque(me).takeUnretainedValue().render(out.assumingMemoryBound(to: Float.self), frames: n)
            return noErr
        }, inputProcRefCon: Unmanaged.passUnretained(self).toOpaque())
        st = AudioUnitSetProperty(u, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, &callback, UInt32(MemoryLayout.size(ofValue: callback)))
        guard st == noErr else { return "the sound output refused the callback (\(st))" }
        st = AudioUnitInitialize(u)
        guard st == noErr else { return "the sound output didn't initialize (\(st))" }
        locked { running = rate }
        st = AudioOutputUnitStart(u)
        guard st == noErr else { return "the sound output didn't start (\(st))" }
        return nil
    }

    /// On the audio thread.
    private func render(_ out: UnsafeMutablePointer<Float>, frames n: Int) {
        os_unfair_lock_lock(lock)
        if sound.buffer.rate == running {
            sound.buffer.pull(out, frames: n, nowUs: hostTimeMicros())
        } else {  // a new stream at another rate: this output is about to go
            out.update(repeating: 0, count: n * 2)
        }
        os_unfair_lock_unlock(lock)
    }
}
