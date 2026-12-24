import CryptoKit
import Foundation

/// Why a call didn't come about.
public enum AwayNoCall: Error, Equatable, Sendable, CustomStringConvertible {
    case line(AwayNoLine)
    /// The computer isn't at the meeting point: off, asleep, offline, or not paired any more.
    case notThere
    /// The server or the computer has too many calls.
    case busy
    /// The computer takes no connections at the moment.
    case notNow
    case noAnswer
    case cancelled
    case failed(String)

    public var description: String {
        switch self {
        case let .line(e): return "\(e)"
        case .notThere: return "the computer is off, asleep or offline"
        case .busy: return "the computer or the server is busy"
        case .notNow: return "the computer isn't taking connections right now"
        case .noAnswer: return "the computer didn't answer"
        case .cancelled: return "cancelled"
        case let .failed(e): return e
        }
    }
}

/// The viewer's side: calls one host through a meeting point. Its session then runs over the carrier's
/// local connection (`AwayCarrier.connect`) as over any other one, `ClientPreamble` first.
public final class AwayCall: @unchecked Sendable {
    /// The server gives a host 15 s.
    private static let answerWithin: TimeInterval = 16

    private let link: AwayLink, factory: CloudWebSocketFactory
    private let queue = DispatchQueue(label: "glide.away.call", qos: .userInteractive)
    private var line: AwayLine?
    private var done: ((Result<AwayCarrier, AwayNoCall>) -> Void)?

    /// `done` is called once, on a queue of its own, after up to half a minute.
    public init(_ link: AwayLink, own: Curve25519.KeyAgreement.PrivateKey, host: Data, factory: @escaping CloudWebSocketFactory = AwayLine.sockets,
                done: @escaping (Result<AwayCarrier, AwayNoCall>) -> Void) {
        (self.link, self.factory, self.done) = (link, factory, done)
        // Strong: a call lives until it is done.
        queue.async { self.start(own, host) }
    }

    /// Ends the wait. A call that came about is ended with its carrier.
    public func cancel() { queue.async { self.finish(.failure(.cancelled)) } }

    private func finish(_ r: Result<AwayCarrier, AwayNoCall>) {
        guard let f = done else { return }
        done = nil
        if case .failure = r { line?.closeAfterTheRest() }
        line = nil
        f(r)
    }

    private func start(_ own: Curve25519.KeyAgreement.PrivateKey, _ host: Data) {
        guard done != nil else { return }
        guard let pair = AwayPair(viewer: own, host: host) else { return finish(.failure(.failed("this computer's key can't be used"))) }
        line = AwayLine.open(link, queue: queue, factory: factory) { r in
            switch r {
            case let .failure(e): self.finish(.failure(.line(e)))
            case let .success(l): self.ring(l, pair)
            }
        }
    }

    private func ring(_ line: AwayLine, _ pair: AwayPair) {
        guard done != nil else { return line.close() }
        let box = pair.box(at: link.origin), nV = AwayPair.random()
        var call: UInt32 = 0
        call = line.ring(box, pair.sealRing(box: box, viewer: nV)) { e in
            switch e {
            case let .answer(sealed):
                switch pair.openAnswer(box: box, viewer: nV, sealed) {
                case let (.yes, nH)?: self.start(line, call, pair.tunnel(viewer: nV, host: nH))
                case (.busy, _)?: self.finish(.failure(.busy))
                case (.notNow, _)?: self.finish(.failure(.notNow))
                case nil: self.finish(.failure(.failed("the server passed on an answer that isn't the computer's")))
                }
            case .data: break
            case .end(.nobody): self.finish(.failure(.notThere))
            case .end(.tooMany), .end(.limit): self.finish(.failure(.busy))
            case .end(.left): self.finish(.failure(.noAnswer))
            case .end(nil): self.finish(.failure(.line(.network("the connection ended"))))
            }
        }
        queue.asyncAfter(deadline: .now() + Self.answerWithin) { self.finish(.failure(.noAnswer)) }
    }

    private func start(_ line: AwayLine, _ call: UInt32, _ keys: AwayPair.TunnelKeys) {
        guard done != nil else { return }
        // Looking the server's name up can take a moment; nothing here waits for it but the STUN questions.
        let link = link
        DispatchQueue.global(qos: .userInitiated).async {
            let near = link.isNear
            self.queue.async {
                guard self.done != nil else { return }
                let c = AwayCarrier(line: line, call: call, viewer: true, keys: keys, near: near)
                line.take(call) { c.hear($0) }
                self.finish(.success(c))
            }
        }
    }
}
