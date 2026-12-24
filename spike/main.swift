import Foundation

struct FileFailure: Error { var s: Int, t: String; init(_ s: Int, _ t: String) { self.s = s; self.t = t } }
enum FileStatus { static let io = 1 }

/// The "downloaded" mark in a file next to the file (AppleDouble): how macOS keeps extended attributes where
/// the file system has none.
func companion(_ attributes: [(String, Data)]) -> Data {
    var head = XdrWriter(), entries = Data(), values = Data()
    let sizes = attributes.map { (11 + $0.0.utf8.count + 1 + 3) & ~3 }, start = 120 + sizes.reduce(0, +)
    for ((name, value), size) in zip(attributes, sizes) {
        var e = XdrWriter()
        e.u32(UInt32(start + values.count)); e.u32(UInt32(value.count))
        var d = e.data + [0, 0, UInt8(name.utf8.count + 1)] + Data(name.utf8)
        d.append(Data(count: size - d.count))
        entries.append(d); values.append(value)
    }
    let total = UInt32(start + values.count)
    head.u32(0x0005_1607); head.u32(0x0002_0000); head.fixed(Data("Mac OS X        ".utf8))
    var d = head.data + [0, 2]
    var w = XdrWriter()
    w.u32(9); w.u32(50); w.u32(total - 50); w.u32(2); w.u32(total); w.u32(0)
    d += w.data + Data(count: 34)
    var a = XdrWriter()
    a.u32(0x4154_5452); a.u32(0); a.u32(total); a.u32(UInt32(start)); a.u32(UInt32(values.count)); a.u32(0); a.u32(0); a.u32(0)
    return d + a.data + [0, 0, 0, UInt8(attributes.count)] + entries + values
}
let mark = companion([("com.apple.quarantine", Data("0081;00000000;Glide;".utf8))])

/// What the trial serves. Contents are a pattern, and some are slow or fail.
final class Trial: NfsFiles, @unchecked Sendable {
    struct F { var node: NfsNode, parent: UInt64, how = "" }
    var all: [UInt64: F] = [1: F(node: NfsNode(name: "", isDir: true), parent: 1)]
    let q = DispatchQueue(label: "read", attributes: .concurrent), out = NSLock()
    var last: UInt64 = 1
    let begun = Date()

    func log(_ s: String) { out.withLock { print(String(format: "%8.3f", Date().timeIntervalSince(begun)), s); fflush(stdout) } }
    @discardableResult func add(_ dir: UInt64, _ name: String, _ size: UInt64? = nil, _ how: String = "") -> UInt64 {
        last += 1
        all[last] = F(node: NfsNode(name: name, isDir: size == nil, size: size ?? 0, mtimeMs: 1_700_000_000_123), parent: dir, how: how)
        return last
    }
    init() {
        let clip = add(1, "1")
        add(clip, "hello.txt", 6); add(clip, "empty", 0); add(clip, "marked.txt", 6); add(clip, "._marked.txt", UInt64(mark.count)); add(clip, "big.bin", 300 << 20); add(clip, "slow.bin", 2 << 20, "slow")
        add(clip, "late.bin", 1000, "late"); add(clip, "fails.bin", 3 << 20, "fails"); add(clip, "never.bin", 1000, "never")
        add(clip, "later.bin", 1000, "jukebox")
        let f = add(clip, "Ordner ü")
        add(f, "ä.txt", 3)
        let many = add(clip, "many")
        for i in 0..<3000 { add(many, "file number \(i).txt", UInt64(i % 50)) }
    }
    func node(_ id: UInt64) -> NfsNode? { all[id]?.node }
    func children(_ dir: UInt64) -> [UInt64] { all.filter { $0.value.parent == dir && $0.key != 1 }.keys.sorted() }
    func child(_ dir: UInt64, _ name: String) -> UInt64? {
        let c = all.first { $0.value.parent == dir && $0.key != 1 && Array($0.value.node.name.utf8) == Array(name.utf8) }?.key
        if c == nil { log("no such name: \(name.debugDescription)") }
        return c
    }
    static func pattern(_ o: UInt64, _ n: Int) -> Data { Data((o..<o + UInt64(n)).map { UInt8(truncatingIfNeeded: ($0 / 7) ^ ($0 >> 11)) }) }
    func read(_ id: UInt64, offset: UInt64, count: Int, _ done: @escaping @Sendable (Result<Data, NfsStatus>) -> Void) {
        let f = all[id]!
        if f.node.name != "big.bin" || offset % (50 << 20) == 0 { log("read \(f.node.name) \(offset) +\(count)") }
        q.async { [self] in
            switch f.how {
            case "slow": Thread.sleep(forTimeInterval: 0.5)
            case "late": Thread.sleep(forTimeInterval: 45)
            case "never": return
            case "fails" where offset >= 1 << 20: return done(.failure(.io))
            case "jukebox" where Date().timeIntervalSince(begun) < 200 && !asked(id): return done(.failure(.tryLater))
            default: break
            }
            if f.node.name.hasPrefix("._") { return done(.success(mark.dropFirst(Int(offset)).prefix(count))) }
            done(.success(f.node.size == 6 ? Data("hello\n".utf8) : f.node.name == "big.bin" ? Data(count: count) : Self.pattern(offset, count)))
        }
    }
    private var count: [UInt64: Int] = [:]
    /// The first three times, not yet.
    private func asked(_ id: UInt64) -> Bool { out.withLock { count[id, default: 0] += 1; return count[id]! > 3 } }
}

setvbuf(stdout, nil, _IOLBF, 0)
let t = Trial()
// Says who asks: the user of each request, the first time.
nonisolated(unsafe) var seen: Set<String> = []
let s = try NfsSocket(in: URL(fileURLWithPath: CommandLine.arguments[1]), NfsAnswers(t), watch: { prog, proc, uid in
    let k = "program \(prog) procedure \(proc) from user \(uid.map(String.init) ?? "none")"
    if t.out.withLock({ seen.insert(k).inserted }) { t.log(k) }
})
NfsAnswers.note = { t.log($0) }
t.log("root level \(NfsAnswers.rootLevel)")
t.log("ready at \(s.path)")
dispatchMain()
