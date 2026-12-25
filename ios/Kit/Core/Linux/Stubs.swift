import Foundation

// Stand-ins for the files of GlideCore that need Apple's audio and socket interfaces (Audio.swift,
// UdpSocket.swift). For tests on Linux only.

public enum AudioCodec: UInt8, Sendable { case off = 0, pcmS16 = 1, opus = 2 }

public struct AudioConfig: Equatable, Sendable {
    public var codec: AudioCodec, sampleRate: UInt32, channels: UInt8, frameSamples: UInt16
    func write(_ w: inout ByteWriter) { w.u8(codec.rawValue); w.u32(sampleRate); w.u8(channels); w.u16(frameSamples) }
    static func read(_ r: inout ByteReader) throws -> AudioConfig {
        let c = AudioCodec(rawValue: try r.u8()) ?? .off
        return AudioConfig(codec: c, sampleRate: try r.u32(), channels: try r.u8(), frameSamples: try r.u16())
    }
}

public struct UdpPeer: Hashable, Sendable {
    public var ip: String, port: UInt16
    static func make(ip: String, port: UInt16, family: Int32) -> UdpPeer? { UdpPeer(ip: ip, port: port) }
}

/// Never opens: the viewer declines the host's offer, and the video stays on TCP.
final class UdpSocket: @unchecked Sendable {
    enum Failure: Error { case socket(String) }
    let port: UInt16 = 0, family: Int32 = 0
    var onSendError: ((String) -> Void)?
    init(port: UInt16, sendBuffer: Int, receiveBuffer: Int, queue: DispatchQueue) throws { throw Failure.socket("not in the Linux tests") }
    func register(connId: UInt32, _ handler: @escaping (Data, UdpPeer) -> Void) {}
    func read(max: Int) -> Bool { true }
    func send(_ d: Data, to: UdpPeer) {}
    func close() {}
}
