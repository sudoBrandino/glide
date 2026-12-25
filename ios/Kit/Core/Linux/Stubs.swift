import Foundation

// A stand-in for the file of GlideCore that needs Apple's socket interface (UdpSocket.swift). For tests on
// Linux only.

public struct UdpPeer: Hashable, Sendable {
    public var ip: String, port: UInt16
    static func make(ip: String, port: UInt16, family: Int32) -> UdpPeer? { UdpPeer(ip: ip, port: port) }
}

/// Never opens: the viewer declines the host's offer, and the video stays on TCP.
final class UdpSocket: @unchecked Sendable {
    enum Failure: Error { case socket(String) }
    let port: UInt16 = 0, family: Int32 = 0
    var onSendError: ((String) -> Void)?
    init(port: UInt16, interface: String?, sendBuffer: Int, receiveBuffer: Int, queue: DispatchQueue) throws { throw Failure.socket("not in the Linux tests") }
    func register(connId: UInt32, _ handler: @escaping (Data, UdpPeer) -> Void) {}
    func read(max: Int) -> Bool { true }
    func send(_ d: Data, to: UdpPeer) {}
    func close() {}
}
