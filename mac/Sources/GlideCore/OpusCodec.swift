import AudioToolbox
import Foundation

// macOS's own Opus codec. Always 48 kHz and 20 ms (docs/PROTOCOL.md §3.2).

/// One packet in or out of an AudioConverter at a time.
private final class OpusConverter {
    private let converter: AudioConverterRef
    /// For the packet that is being converted.
    private var input = UnsafeRawBufferPointer(start: nil, count: 0)
    private var inputPackets: UInt32 = 0
    private let inputChannels: UInt32
    private let description = UnsafeMutablePointer<AudioStreamPacketDescription>.allocate(capacity: 1)
    private let describes: Bool

    /// The converter asks for more than there is: nothing is wrong, this was all.
    private static let noMore: OSStatus = 1

    init?(from: AudioStreamBasicDescription, to: AudioStreamBasicDescription) {
        var (from, to, new) = (from, to, AudioConverterRef?.none)
        description.initialize(to: AudioStreamPacketDescription())
        guard AudioConverterNew(&from, &to, &new) == noErr, let new else {
            description.deallocate()
            return nil
        }
        converter = new
        inputChannels = from.mChannelsPerFrame
        describes = from.mFormatID == kAudioFormatOpus
    }

    deinit {
        AudioConverterDispose(converter)
        description.deallocate()
    }

    static func opus(_ channels: Int) -> AudioStreamBasicDescription {
        AudioStreamBasicDescription(mSampleRate: Double(Opus.rate), mFormatID: kAudioFormatOpus, mFormatFlags: 0, mBytesPerPacket: 0,
                                    mFramesPerPacket: UInt32(Opus.frame), mBytesPerFrame: 0, mChannelsPerFrame: UInt32(channels), mBitsPerChannel: 0, mReserved: 0)
    }

    static func float(_ channels: Int) -> AudioStreamBasicDescription {
        let bytes = UInt32(channels * 4)
        return AudioStreamBasicDescription(mSampleRate: Double(Opus.rate), mFormatID: kAudioFormatLinearPCM,
                                           mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | kAudioFormatFlagsNativeEndian,
                                           mBytesPerPacket: bytes, mFramesPerPacket: 1, mBytesPerFrame: bytes, mChannelsPerFrame: UInt32(channels), mBitsPerChannel: 32, mReserved: 0)
    }

    @discardableResult
    func set(_ property: AudioConverterPropertyID, _ value: UInt32) -> Bool {
        var v = value
        return AudioConverterSetProperty(converter, property, UInt32(MemoryLayout<UInt32>.size), &v) == noErr
    }

    /// How many frames of silence come out before the first one that went in.
    var leadingFrames: Int? {
        var p = AudioConverterPrimeInfo(), size = UInt32(MemoryLayout<AudioConverterPrimeInfo>.size)
        guard AudioConverterGetProperty(converter, kAudioConverterPrimeInfo, &size, &p) == noErr else { return nil }
        return Int(p.leadingFrames)
    }

    /// Converts `packets` packets (frames, for PCM) at `data`. Returns how many bytes and packets came out, or
    /// nil if it failed.
    func convert(_ data: UnsafeRawBufferPointer, packets: Int, into out: UnsafeMutableRawBufferPointer, most: Int, channels: Int) -> (bytes: Int, packets: Int)? {
        (input, inputPackets) = (data, UInt32(packets))
        defer { (input, inputPackets) = (UnsafeRawBufferPointer(start: nil, count: 0), 0) }
        var list = AudioBufferList(mNumberBuffers: 1, mBuffers: AudioBuffer(mNumberChannels: UInt32(channels), mDataByteSize: UInt32(out.count), mData: out.baseAddress))
        var made = UInt32(most)
        var descriptions = AudioStreamPacketDescription()
        let st = withUnsafeMutablePointer(to: &descriptions) { d in
            AudioConverterFillComplexBuffer(converter, { _, count, buffers, descriptions, me in
                Unmanaged<OpusConverter>.fromOpaque(me!).takeUnretainedValue().supply(count, buffers, descriptions)
            }, Unmanaged.passUnretained(self).toOpaque(), &made, &list, describes ? nil : d)
        }
        guard st == noErr || st == Self.noMore else {
            AudioConverterReset(converter)
            return nil
        }
        return (Int(list.mBuffers.mDataByteSize), Int(made))
    }

    private func supply(_ count: UnsafeMutablePointer<UInt32>, _ buffers: UnsafeMutablePointer<AudioBufferList>,
                        _ descriptions: UnsafeMutablePointer<UnsafeMutablePointer<AudioStreamPacketDescription>?>?) -> OSStatus {
        guard inputPackets > 0 else {
            count.pointee = 0
            return Self.noMore
        }
        count.pointee = inputPackets
        buffers.pointee.mNumberBuffers = 1
        buffers.pointee.mBuffers = AudioBuffer(mNumberChannels: inputChannels, mDataByteSize: UInt32(input.count), mData: UnsafeMutableRawPointer(mutating: input.baseAddress))
        if describes, let descriptions {
            description.pointee = AudioStreamPacketDescription(mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: UInt32(input.count))
            descriptions.pointee = description
        }
        inputPackets = 0
        return noErr
    }
}

final class OpusEncoder {
    private let converter: OpusConverter
    private let channels: Int
    /// The encoder makes packets of one size by itself. If not, it gets fewer bits than there is room for, and
    /// `OpusPadding` does the rest.
    private let constant: Bool
    private var out = [UInt8](repeating: 0, count: Opus.maxBytes)
    /// Samples per channel that come out of the decoder before the first one that went in here.
    let lookahead: Int

    /// Apple's encoder has no setting for `voice` (or for music). It takes out what is below about 60 Hz, which
    /// shifts low tones a little: 11° at 440 Hz (macOS 27).
    init?(channels: Int, bitsPerSecond: Int, voice _: Bool) {
        guard let c = OpusConverter(from: OpusConverter.float(channels), to: OpusConverter.opus(channels)) else { return nil }
        converter = c
        self.channels = channels
        constant = c.set(kAudioCodecPropertyBitRateControlMode, kAudioCodecBitRateControlMode_Constant)
        lookahead = c.leadingFrames ?? 312
        setBitsPerSecond(bitsPerSecond)
    }

    func setBitsPerSecond(_ bps: Int) { converter.set(kAudioConverterEncodeBitRate, UInt32(constant ? bps : bps * 3 / 4)) }

    /// `Opus.frame` interleaved frames; nil if no packet is ready yet.
    func encode(_ samples: UnsafePointer<Float>) -> Data? {
        out.withUnsafeMutableBytes { o in
            guard let r = converter.convert(UnsafeRawBufferPointer(start: samples, count: Opus.frame * channels * 4), packets: Opus.frame, into: o, most: 1, channels: channels),
                  r.packets == 1, r.bytes > 0, r.bytes <= o.count else { return nil }
            return Data(o[0..<r.bytes])
        }
    }
}

final class OpusDecoder {
    private let converter: OpusConverter
    private let channels: Int
    private var began = false

    init?(channels: Int) {
        guard let c = OpusConverter(from: OpusConverter.opus(channels), to: OpusConverter.float(channels)) else { return nil }
        converter = c
        self.channels = channels
    }

    /// Writes interleaved samples and returns how many frames, at most `Opus.frame`; nil if the packet is broken.
    func decode(_ packet: Data, into out: UnsafeMutablePointer<Float>) -> Int? {
        let room = UnsafeMutableRawBufferPointer(start: out, count: Opus.frame * channels * 4)
        guard let r = packet.withUnsafeBytes({ converter.convert($0, packets: 1, into: room, most: Opus.frame, channels: channels) }), r.packets > 0 else {
            began = false  // the converter starts again
            return nil
        }
        defer { began = true }
        if !began, r.packets < Opus.frame {
            // It leaves out the start of the first packet. The times count it.
            let missing = (Opus.frame - r.packets) * channels
            memmove(out + missing, out, r.packets * channels * 4)
            out.update(repeating: 0, count: missing)
            return Opus.frame
        }
        return min(r.packets, Opus.frame)
    }
}
