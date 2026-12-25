import CoreText
import Network
import CoreVideo
import Foundation
import GlideCore
import VideoToolbox

/// `glide-host --encode-bench [SECONDS] --matrix [--sizes 3840x2160,2560x1440,1920x1080]
/// [--fps 60,120] [--inflight 1,2] [--ll off,on] [--sparse-hz N] [--json PATH] [--h264 [--processor] [--profile high,main,baseline]]`
///
/// Offline capture -> encode latency for docs/LATENCY.md, per capture size. A timer stands in for
/// ScreenCaptureKit: it delivers a new frame every 1/fps (full-screen text scrolling, the worst
/// case for a desktop) and the pump below schedules them exactly like `VideoPipeline.pump()`:
/// latest frame wins, at most `inflight` frames inside VideoToolbox, the next submit as soon as a
/// slot frees up. Frames are rendered once at 3840x2160 (a 1920x1080@2x desktop, 26 px text) and
/// scaled down to each capture size, as SCK's `scalesToFit` does for a `maxWidth` cap. Same
/// `VideoEncoder`, same auto bitrate as the host. Never captures, listens or touches the network.
///
/// Reports per run: encode time (submit -> output), capture -> encoded latency (what the viewer
/// waits for: queueing behind a busy encoder plus the encode), achieved fps, and whether outputs
/// stayed in submit order. The hardware encoder is shared with a running host: run it while no
/// viewer is connected.
func runLatencyMatrix(seconds: Double, args: [String]) -> Never {
    func list(_ flag: String, _ def: [String]) -> [String] {
        guard let i = args.firstIndex(of: flag), i + 1 < args.count else { return def }
        return args[i + 1].split(separator: ",").map { String($0).trimmingCharacters(in: .whitespaces) }
    }
    let sizes: [(Int, Int)] = list("--sizes", ["3840x2160", "2560x1440", "1920x1080"]).compactMap {
        let p = $0.lowercased().split(separator: "x").compactMap { Int($0) }
        return p.count == 2 ? (p[0] & ~1, p[1] & ~1) : nil
    }
    let fpsList = list("--fps", ["60", "120"]).compactMap(Int.init)
    let inflights = list("--inflight", ["1", "2"]).compactMap(Int.init)
    let lls = list("--ll", ["off", "on"]).map { $0 == "on" || $0 == "1" }
    let sparseHz = Int(list("--sparse-hz", ["10"]).first ?? "") ?? 10
    let jsonPath = list("--json", []).first
    // `--chroma 444`: the sharp-mode base layer (BGRA from SCK, 4:4:4 HEVC, LL RC never applies).
    let chroma: Chroma = list("--chroma", ["420"]).first == "444" ? .yuv444 : .yuv420
    let codec: Codec = args.contains("--h264") ? .h264 : .hevc, onProcessor = args.contains("--processor")
    let profiles: [String?] = list("--profile", []).map { "H264_\($0.capitalized)_AutoLevel" }

    // One tall 4K "desktop" page of text (BGRA), scrolled through.
    let srcW = 3840, srcH = 2160, pageH = srcH * 2
    let page = CGContext(data: nil, width: srcW, height: pageH, bitsPerComponent: 8, bytesPerRow: srcW * 4, space: CGColorSpaceCreateDeviceRGB(),
                         bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)!
    page.setFillColor(red: 0.97, green: 0.97, blue: 0.97, alpha: 1)
    page.fill(CGRect(x: 0, y: 0, width: srcW, height: pageH))
    let font = CTFontCreateWithName("Menlo" as CFString, 26, nil)
    let words = ["func", "let", "var", "return", "glide", "latency", "encoder", "frame", "capture", "present", "scanout", "{", "}", "=", "(", ")", "//", "0x1F"]
    var seed: UInt32 = 1
    func rnd(_ n: Int) -> Int { seed = seed &* 1_103_515_245 &+ 12345; return Int(seed >> 16) % n }
    for line in 0..<(pageH / 34) {
        var s = String(repeating: " ", count: rnd(12))
        while s.count < 230 { s += words[rnd(words.count)] + " " }
        let attr = NSAttributedString(string: s, attributes: [NSAttributedString.Key(kCTFontAttributeName as String): font,
                                                              NSAttributedString.Key(kCTForegroundColorAttributeName as String): CGColor(gray: CGFloat(rnd(3)) * 0.25, alpha: 1)])
        page.textPosition = CGPoint(x: 40, y: CGFloat(pageH - 34 * (line + 1)))
        CTLineDraw(CTLineCreateWithAttributedString(attr), page)
    }
    let pagePx = page.data!.assumingMemoryBound(to: UInt8.self)
    var transfer: VTPixelTransferSession?
    VTPixelTransferSessionCreate(allocator: nil, pixelTransferSessionOut: &transfer)
    VTSessionSetProperty(transfer!, key: kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, value: kCVImageBufferYCbCrMatrix_ITU_R_709_2)
    let attrs = [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary
    var src: CVPixelBuffer?
    CVPixelBufferCreate(nil, srcW, srcH, kCVPixelFormatType_32BGRA, attrs, &src)

    /// `count` NV12 frames at w x h, each scrolled `step` source px further than the last.
    func ring(w: Int, h: Int, count: Int, step: Int) -> [CVPixelBuffer] {
        (0..<count).map { i in
            CVPixelBufferLockBaseAddress(src!, [])
            let dst = CVPixelBufferGetBaseAddress(src!)!.assumingMemoryBound(to: UInt8.self), bpr = CVPixelBufferGetBytesPerRow(src!)
            for y in 0..<srcH { memcpy(dst + y * bpr, pagePx + ((y + i * step) % pageH) * srcW * 4, srcW * 4) }
            CVPixelBufferUnlockBaseAddress(src!, [])
            var nv12: CVPixelBuffer?
            CVPixelBufferCreate(nil, w, h, chroma == .yuv444 ? kCVPixelFormatType_32BGRA : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, attrs, &nv12)
            VTPixelTransferSessionTransferImage(transfer!, from: src!, to: nv12!)
            return nv12!
        }
    }

    struct Run {
        var encodeMs: [Double] = [], latencyMs: [Double] = []
        var encoded = 0, captured = 0, skipped = 0, bytes = 0, outOfOrder = 0, failed = 0
        var seconds = 0.0
    }
    /// Captures arrive every 1/`captureHz` s (on a timer, like SCK's minimumFrameInterval); the
    /// encoder runs at the nominal `fps` (ExpectedFrameRate, PTS spacing, auto bitrate).
    func run(frames: [CVPixelBuffer], w: Int, h: Int, fps: Int, captureHz: Int, inflight: Int, ll: Bool, profile: String? = nil) -> Run {
        let bps = min(Int(Double(w * h * fps) * (chroma == .yuv444 ? 0.25 : 0.2)), 250_000_000)
        let enc = try! VideoEncoder(.init(width: w, height: h, codec: codec, chroma: chroma, fps: fps, bitrate: bps, lowLatencyRC: ll, onProcessor: onProcessor, profile: profile))
        let q = DispatchQueue(label: "bench.pipe", qos: .userInteractive)
        var r = Run()
        var latest: (pb: CVPixelBuffer, us: UInt64)?
        var dirty = false, encoding = 0, ptsIndex: Int64 = 0, lastOut: Int64 = 0, frameIndex = 0
        var measuring = false
        let warmup = 0.5
        let done = DispatchSemaphore(value: 0)
        func pump() {
            guard dirty, encoding < inflight, let f = latest else { return }
            dirty = false
            encoding += 1
            ptsIndex += 1
            let myPts = ptsIndex
            let counted = measuring
            enc.encode(f.pb, pts: CMTime(value: myPts, timescale: CMTimeScale(fps))) { result, _, ms in
                let outUs = hostTimeMicros()
                q.async {
                    encoding -= 1
                    if myPts < lastOut { r.outOfOrder += 1 }
                    lastOut = max(lastOut, myPts)
                    if counted && measuring {
                        if let d = result.data {
                            r.encoded += 1
                            r.bytes += d.count
                            r.encodeMs.append(ms)
                            r.latencyMs.append(Double(outUs - f.us) / 1000)
                        } else { r.failed += 1 }
                    }
                    if case .lost = result { enc.requestKeyframe() }
                    pump()
                }
            }
        }
        let timer = DispatchSource.makeTimerSource(flags: .strict, queue: q)
        let start = hostTimeMicros()
        var stopAt: UInt64 = .max
        timer.schedule(deadline: .now(), repeating: 1.0 / Double(captureHz), leeway: .nanoseconds(0))
        timer.setEventHandler {
            let now = hostTimeMicros()
            if !measuring, stopAt == .max, Double(now - start) / 1e6 >= warmup {
                measuring = true
                stopAt = now + UInt64(seconds * 1e6)
            }
            if now >= stopAt {
                measuring = false
                timer.cancel()
                done.signal()
                return
            }
            if measuring { r.captured += 1; if dirty { r.skipped += 1 } }
            latest = (frames[frameIndex % frames.count], now)
            frameIndex += 1
            dirty = true
            pump()
        }
        timer.resume()
        done.wait()
        // Let the frames still inside VideoToolbox finish before the session goes away.
        let drainUntil = Date().addingTimeInterval(1)
        while q.sync(execute: { encoding }) > 0, Date() < drainUntil { Thread.sleep(forTimeInterval: 0.005) }
        enc.invalidate()
        r.seconds = seconds
        return r
    }
    func pct(_ a: [Double], _ p: Double) -> Double { let s = a.sorted(); return s.isEmpty ? .nan : s[min(s.count - 1, Int(Double(s.count) * p))] }

    var rows: [[String: Any]] = []
    print("latency matrix: \(codec)\(onProcessor ? " on the processor" : "") \(chroma == .yuv444 ? "4:4:4 (sharp mode)" : "4:2:0 (fast mode)"), auto bitrate (\(chroma == .yuv444 ? "0.25" : "0.2") bit/px), full-screen text scroll, \(seconds)s per run after 0.5s warm-up")
    print("| Capture | fps | in-flight | LL RC | encode p50 / p95 ms | capture→encoded p50 / p95 ms | achieved fps | skipped | KB/frame | order |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    for (w, h) in sizes {
        let frames = ring(w: w, h: h, count: 24, step: 9)
        for profile in profiles.isEmpty ? [nil] : profiles {
        if let profile { print("\(profile):") }
        for fps in fpsList {
            for inflight in inflights {
                for ll in lls {
                    let r = run(frames: frames, w: w, h: h, fps: fps, captureHz: fps, inflight: inflight, ll: ll, profile: profile)
                    let fpsOut = Double(r.encoded) / r.seconds
                    print(String(format: "| %dx%d | %d | %d | %@ | %.1f / %.1f | %.1f / %.1f | %.1f | %d of %d | %.0f | %@ |",
                                 w, h, fps, inflight, ll ? "on" : "off", pct(r.encodeMs, 0.5), pct(r.encodeMs, 0.95),
                                 pct(r.latencyMs, 0.5), pct(r.latencyMs, 0.95), fpsOut, r.skipped, r.captured,
                                 Double(r.bytes) / Double(max(1, r.encoded)) / 1024, r.outOfOrder == 0 ? "ok" : "\(r.outOfOrder) late" as NSString))
                    rows.append(["scenario": "scroll", "profile": profile ?? "", "chroma": chroma == .yuv444 ? "444" : "420", "w": w, "h": h, "fps": fps, "inflight": inflight, "ll": ll,
                                 "encode_p50": pct(r.encodeMs, 0.5), "encode_p95": pct(r.encodeMs, 0.95),
                                 "latency_p50": pct(r.latencyMs, 0.5), "latency_p95": pct(r.latencyMs, 0.95),
                                 "fps_out": fpsOut, "skipped": r.skipped, "captured": r.captured, "out_of_order": r.outOfOrder,
                                 "kb_per_frame": Double(r.bytes) / Double(max(1, r.encoded)) / 1024, "failed": r.failed])
                }
            }
        }
        }
    }
    // Interactive use: isolated changes (typing) at `sparseHz`, encoder nominally at 60 fps.
    if sparseHz > 0 {
        print("\nisolated frames (a change every \(1000 / sparseHz) ms, typing-like), encoder at 60 fps, 1 in flight")
        print("| Capture | LL RC | encode p50 / p95 ms | KB/frame |")
        print("|---|---|---|---|")
        for (w, h) in sizes {
            let frames = ring(w: w, h: h, count: 8, step: 34)
            for ll in lls {
                let r = run(frames: frames, w: w, h: h, fps: 60, captureHz: sparseHz, inflight: 1, ll: ll)
                print(String(format: "| %dx%d | %@ | %.1f / %.1f | %.0f |", w, h, ll ? "on" : "off", pct(r.encodeMs, 0.5), pct(r.encodeMs, 0.95),
                             Double(r.bytes) / Double(max(1, r.encoded)) / 1024))
                rows.append(["scenario": "sparse", "w": w, "h": h, "fps": 60, "capture_hz": sparseHz, "inflight": 1, "ll": ll,
                             "encode_p50": pct(r.encodeMs, 0.5), "encode_p95": pct(r.encodeMs, 0.95),
                             "kb_per_frame": Double(r.bytes) / Double(max(1, r.encoded)) / 1024])
            }
        }
    }
    if let jsonPath, let data = try? JSONSerialization.data(withJSONObject: rows.map { $0.mapValues { v -> Any in
        if let d = v as? Double, !d.isFinite { return NSNull() }
        return v
    } }, options: [.prettyPrinted, .sortedKeys]) {
        try? data.write(to: URL(fileURLWithPath: jsonPath))
        print("wrote \(jsonPath)")
    }
    exit(0)
}

/// `glide-host --encode-bench [SECONDS] --send-sim [--link-mbps 20]`: the host's video send path
/// over loopback TCP, against a reader throttled to `--link-mbps` (a Wi-Fi-speed viewer link).
/// 60 fps of 60 KB deltas (more than the link carries) plus a "display change" at t = 2 s: three
/// re-captures 0.4 s apart, each starting with a 1 MB keyframe, and a viewer keyframe request.
/// Compares the old gate (encode while under 6 MiB in the channel) with `VideoSendQueue`, and
/// reports enqueue -> received per frame (one clock, so exact). Never captures or encodes.
func runSendSim(seconds: Double, args: [String]) -> Never {
    let mbps = args.firstIndex(of: "--link-mbps").flatMap { i in i + 1 < args.count ? Double(args[i + 1]) : nil } ?? 20
    let bytesPerSec = mbps * 1e6 / 8
    let duration = max(seconds, 6)

    struct Outcome { var lat: [(atS: Double, ms: Double)] = []; var sentFrames = 0, keyframes = 0, dropped = 0, sentBytes = 0 }
    func simulate(newQueue: Bool, backlog: Bool) -> Outcome {
        let q = DispatchQueue(label: "sim.net")
        var out = Outcome()
        let lock = NSLock()
        let start = hostTimeMicros()
        // The "link": a BSD socket reader with a small receive buffer (so the backlog builds on the
        // sending side, as behind a slow link, not in an unread receive buffer the sender
        // already sees acknowledged), reading at `bytesPerSec`. Parses [u32 len][u64 enqueuedUs][payload].
        let ls = socket(AF_INET, SOCK_STREAM, 0)
        var one: Int32 = 1, rcv: Int32 = 32 * 1024
        setsockopt(ls, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(ls, SOL_SOCKET, SO_RCVBUF, &rcv, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in()
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        addr.sin_port = 0
        withUnsafePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { _ = bind(ls, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) } }
        listen(ls, 1)
        var bound = sockaddr_in(), blen = socklen_t(MemoryLayout<sockaddr_in>.size)
        withUnsafeMutablePointer(to: &bound) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { _ = getsockname(ls, $0, &blen) } }
        let port = UInt16(bigEndian: bound.sin_port)
        let reader = Thread {
            let fd = accept(ls, nil, nil)
            setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &rcv, socklen_t(MemoryLayout<Int32>.size))
            var buf = Data()
            var chunk = [UInt8](repeating: 0, count: 8 * 1024)
            var t0 = Double(hostTimeMicros())
            var total = 0.0
            while true {
                let n = read(fd, &chunk, chunk.count)
                if n <= 0 { break }
                buf.append(contentsOf: chunk[0..<n])
                total += Double(n)
                while buf.count >= 12 {
                    let len = buf.prefix(4).withUnsafeBytes { Int(UInt32(bigEndian: $0.loadUnaligned(as: UInt32.self))) }
                    guard buf.count >= 12 + len else { break }
                    let enq = buf.dropFirst(4).prefix(8).withUnsafeBytes { UInt64(bigEndian: $0.loadUnaligned(as: UInt64.self)) }
                    let now = hostTimeMicros()
                    lock.withLock { out.lat.append((Double(now - start) / 1e6, Double(now - enq) / 1000)) }
                    buf.removeFirst(12 + len)
                }
                let due = t0 + total / bytesPerSec * 1e6, now = Double(hostTimeMicros())
                if due > now { usleep(useconds_t(min(due - now, 1e6))) }
                // A link has no burst credit: an idle stretch doesn't let it run faster afterwards.
                else if now - due > 2_000 { t0 = now; total = 0 }
            }
            close(fd)
        }
        reader.start()
        let conn = NWConnection(host: "127.0.0.1", port: NWEndpoint.Port(rawValue: port)!, using: .tcp)
        let connReady = DispatchSemaphore(value: 0)
        conn.stateUpdateHandler = { if case .ready = $0 { connReady.signal() } }
        conn.start(queue: q)
        connReady.wait()

        // Sender: SecureChannel's piece-wise sends and in-flight accounting.
        var inFlight = 0, processedTotal = 0
        var lb = LinkBacklog()
        func send(_ bytes: Int, done: @escaping () -> Void) {
            var d = Data(count: 12 + bytes)
            d.withUnsafeMutableBytes { p in
                p.storeBytes(of: UInt32(bytes).bigEndian, toByteOffset: 0, as: UInt32.self)
                p.storeBytes(of: hostTimeMicros().bigEndian, toByteOffset: 4, as: UInt64.self)
            }
            inFlight += d.count
            var s = d.startIndex
            repeat {
                let e = min(s + 64 * 1024, d.endIndex), n = e - s, last = e == d.endIndex
                conn.send(content: d[s..<e], completion: .contentProcessed { _ in q.async { inFlight -= n; processedTotal += n; if last { done() } } })
                s = e
            } while s < d.endIndex
        }
        var sq = VideoSendQueue<Int>()
        func drain() {
            while let (bytes, token) = sq.next(nowUs: hostTimeMicros()) {
                lock.withLock { out.sentFrames += 1; out.sentBytes += bytes }
                send(bytes) { sq.processed(token); drain() }
            }
        }
        var forceKey = false
        let restarts: Set<Int> = [120, 144, 168]  // frame ticks: t = 2.0, 2.4, 2.8 s
        let viewerRequest = 150
        var tick = 0
        let timer = DispatchSource.makeTimerSource(flags: .strict, queue: q)
        let finished = DispatchSemaphore(value: 0)
        timer.schedule(deadline: .now(), repeating: 1.0 / 60, leeway: .nanoseconds(0))
        timer.setEventHandler {
            tick += 1
            if Double(tick) / 60 > duration { timer.cancel(); finished.signal(); return }
            if restarts.contains(tick) {
                forceKey = true
                if newQueue { lock.withLock { out.dropped += sq.dropAll() } }
            }
            if tick == viewerRequest, !(newQueue && sq.keyframeUnsent) { forceKey = true }
            var canEncode = newQueue ? sq.canEncode(nowUs: hostTimeMicros(), channelBytesInFlight: inFlight) : inFlight < 6 * 1024 * 1024
            if backlog {
                let unacked = (conn.metadata(definition: NWProtocolTCP.definition) as? NWProtocolTCP.Metadata).map { Int($0.availableSendBuffer) } ?? 0
                lb.sample(nowUs: hostTimeMicros(), processedTotal: processedTotal, unacked: unacked)
                if lb.backedUp(pending: unacked + inFlight + sq.queuedBytes) { canEncode = false }
            }
            guard canEncode else { return }  // latest-frame-wins: skip this capture
            let key = forceKey
            forceKey = false
            let bytes = key ? 1_000_000 : 60_000
            if key { lock.withLock { out.keyframes += 1 } }
            if newQueue {
                lock.withLock { out.dropped += sq.push(bytes, bytes: bytes, baseKeyframe: key) }
                drain()
            } else {
                lock.withLock { out.sentFrames += 1; out.sentBytes += bytes }
                send(bytes) {}
            }
        }
        timer.resume()
        finished.wait()
        Thread.sleep(forTimeInterval: 1.5)  // let the reader catch up a little; unread frames don't count
        conn.cancel(); close(ls)
        return lock.withLock { out }
    }
    func pct(_ a: [Double], _ p: Double) -> Double { let s = a.sorted(); return s.isEmpty ? .nan : s[min(s.count - 1, Int(Double(s.count) * p))] }
    print("send sim: loopback TCP, reader throttled to \(Int(mbps)) Mbps, 60 fps x 60 KB deltas, 3 re-captures (1 MB keyframes) at t = 2.0/2.4/2.8 s + a viewer keyframe request at 2.5 s, \(Int(duration)) s")
    print("| Send path | frames sent | keyframes | stale dropped | enqueue→received p50 / p95 / max ms | after the storm (t 2–5 s) p50 / max ms |")
    print("|---|---|---|---|---|---|")
    for (newQueue, backlog) in [(false, false), (true, false), (true, true)] {
        let o = simulate(newQueue: newQueue, backlog: backlog)
        let all = o.lat.map(\.ms), storm = o.lat.filter { $0.atS >= 2 && $0.atS < 5 }.map(\.ms)
        print(String(format: "| %@ | %d | %d | %d | %.0f / %.0f / %.0f | %.0f / %.0f |", !newQueue ? "old: < 6 MiB in flight" : backlog ? "new: age gate + socket backlog budget" : "age gate only",
                     o.sentFrames, o.keyframes, o.dropped, pct(all, 0.5), pct(all, 0.95), all.max() ?? .nan, pct(storm, 0.5), storm.max() ?? .nan))
    }
    exit(0)
}
