import CryptoKit
import Foundation
import GlideCore
@testable import GlideKit
import XCTest
#if canImport(ImageIO)
import ImageIO
#endif

/// Pictures on the clipboard, files both ways and the other computer's folders, against tools/mock_host.py.
final class FilesClipboardTests: XCTestCase {
    /// One white point.
    static let point = Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8/5+hHgAHggJ/PchI7wAAAABJRU5ErkJggg==")!
    /// The start of a PNG of this size, then `more` bytes of nothing.
    static func png(_ w: UInt32, _ h: UInt32, more: Int = 0) -> Data {
        func be(_ n: UInt32) -> Data { withUnsafeBytes(of: n.bigEndian) { Data($0) } }
        return Data([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) + be(13) + Data("IHDR".utf8) + be(w) + be(h) + Data([8, 6, 0, 0, 0]) + Data(count: 4 + more)
    }

    private func session(_ options: [String] = [], _ files: [String: Data] = [:]) throws -> (MockHost, Client) {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--quiet-input", "--no-audio"] + options)
        let c = Client(host)
        XCTAssertTrue(c.pair(), host.log)
        return (host, c)
    }

    private var folders: [URL] = []
    /// A folder with these files.
    private func folder(_ files: [String: Data] = [:]) throws -> URL {
        let d = FileManager.default.temporaryDirectory.appendingPathComponent("glide-files-\(UUID().uuidString)")
        folders.append(d)
        try FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        for (name, data) in files {
            let u = d.appendingPathComponent(name)
            try FileManager.default.createDirectory(at: u.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: u)
        }
        return d
    }
    override func tearDown() { for f in folders { try? FileManager.default.removeItem(at: f) } }

    #if targetEnvironment(simulator) || os(Linux)
    func testDownloadFlushesEachFileWithoutSyncingTheSimulatorHostVolume() throws {
        let root = try folder()
        let entries = ["red.txt", "sky.txt"].map { FileEntry(path: $0, size: 1, mtimeMs: 0) }
        let incoming = try FileIncoming(id: 1, root: root, entries: entries, rel: entries.map { [$0.path] })
        incoming.syncVolume = { _ in XCTFail("unexpected volume flush"); return 0 }
        let data = Data([42])
        for index in entries.indices {
            try incoming.chunk(index: UInt32(index), offset: 0, data: data)
            try incoming.end(index: UInt32(index), sha256: Data(SHA256.hash(data: data)))
        }
        try incoming.syncToDisk()
        // If even the last file cannot be flushed, the sender must not get FileDone.
        try FileManager.default.removeItem(at: root.appendingPathComponent("sky.txt"))
        XCTAssertThrowsError(try incoming.syncToDisk()) { XCTAssertTrue($0 is FileFailure) }
    }
    #endif

    private func random(_ n: Int) -> Data {
        var g = SystemRandomNumberGenerator()
        var d = Data(capacity: n + 8)
        while d.count < n { withUnsafeBytes(of: g.next()) { d.append(contentsOf: $0) } }
        return d.prefix(n)
    }

    /// Like `until`, and the main queue goes on: folders are shown there.
    private func untilShown(_ seconds: TimeInterval, _ ok: () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end {
            if ok() { return true }
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        return ok()
    }

    private func copy(_ c: Client, _ seconds: TimeInterval = 6) -> ClipboardCopyResult? {
        let got = expectation(description: "copied")
        let box = Box<ClipboardCopyResult?>(nil)
        c.link.copy { box.value = $0; got.fulfill() }
        wait(for: [got], timeout: seconds)
        return box.value
    }
    private func paste(_ c: Client, _ p: ClipboardPayload) -> Bool? {
        let got = expectation(description: "pasted")
        let box = Box<Bool?>(nil)
        c.link.paste(p) { box.value = $0; got.fulfill() }
        wait(for: [got], timeout: 10)
        return box.value
    }
    private final class Box<T>: @unchecked Sendable { var value: T; init(_ v: T) { value = v } }

    // MARK: Hello

    func testHelloAnnouncesFiles() throws {
        let (host, c) = try session()
        let line = try XCTUnwrap(host.log.split(separator: "\n").first { $0.contains("ClientHello") }, host.log)
        let hex = try XCTUnwrap(line.range(of: "caps=0b[01]+", options: .regularExpression), String(line))
        let caps = CodecCaps(rawValue: try XCTUnwrap(UInt32(line[hex].dropFirst(7), radix: 2)))
        XCTAssertTrue(caps.contains(.files) && caps.contains(.clipboardSwitch))
        for no in [CodecCaps.secureScreens, .clipboard, .fileClip, .viewerFileClip] { XCTAssertTrue(caps.isDisjoint(with: no), "\(no)") }
        XCTAssertTrue(until(5) { c.state.files != nil })
        XCTAssertEqual(c.state.files, ViewerFiles.State(sends: true, gets: true), "no folders without the host's word")
        XCTAssertTrue(c.state.clipboard && c.state.clipboardImages)
    }

    func testHostWithoutFiles() throws {
        let (host, c) = try session(["--no-files"])
        XCTAssertFalse(until(0.5) { c.state.files != nil })
        c.link.sendFiles([try folder(["a.txt": Data("a".utf8)]).appendingPathComponent("a.txt")])
        XCTAssertTrue(until(5) { c.notices.contains { $0.contains("doesn't accept files") } }, "\(c.notices)")
        XCTAssertFalse(host.log.contains("FileOffer"))
    }

    // MARK: One clipboard action at a time

    func testDesktopMustAcceptInputBeforeSharingOrTyping() {
        var state = LinkState()
        state.phase = .streaming
        state.clipboard = true
        state.caps = [.text]
        XCTAssertTrue(state.canShareClipboard && state.typesClipboard)
        state.inputReaches = false
        XCTAssertFalse(state.canShareClipboard || state.typesClipboard)
        state.inputReaches = true
        state.atDesktop = false
        XCTAssertFalse(state.canShareClipboard || state.typesClipboard)
    }

    func testPasteOwnsTheClipboardUntilItsKeys() throws {
        let (host, c) = try session(["--clip-on-copy", "selected"])
        XCTAssertTrue(until(5) { c.state.canShareClipboard })
        let first = expectation(description: "pasted"), second = expectation(description: "refused another paste")
        let copyAttempt = expectation(description: "refused a copy")
        c.link.paste("first") { ok in XCTAssertTrue(ok); first.fulfill() }
        c.link.paste("second") { ok in XCTAssertFalse(ok); second.fulfill() }
        c.link.copy { r in XCTAssertTrue(r.isEmpty); copyAttempt.fulfill() }
        wait(for: [first, second, copyAttempt], timeout: 5)
        XCTAssertTrue(until(5) { host.log.contains("Key usage=0x19 down") }, host.log)
        XCTAssertTrue(host.log.contains("'first'"))
        XCTAssertFalse(host.log.contains("'second'") || host.log.contains("Key usage=0x06 down"), host.log)
        XCTAssertEqual(copy(c)?.text, "selected")
        XCTAssertTrue(until(5) { host.log.contains("ClipboardSwitch off") }, host.log)
    }

    func testLeavingTheAppCancelsClipboardKeys() throws {
        let (host, c) = try session(["--clip-on-copy", "selected"])
        XCTAssertTrue(until(5) { c.state.canShareClipboard })
        let stopped = expectation(description: "paste stopped")
        c.link.paste(ClipboardPayload(png: Self.point)) { ok in XCTAssertFalse(ok); stopped.fulfill() }
        c.link.enterBackground()
        wait(for: [stopped], timeout: 5)
        XCTAssertTrue(until(5) { host.log.contains("ClipboardSwitch off") }, host.log)
        XCTAssertTrue(try XCTUnwrap(copy(c)).isEmpty)
        c.link.enterForeground()
        XCTAssertEqual(copy(c)?.text, "selected")
        XCTAssertFalse(until(0.6) { host.log.contains("Key usage=0x19 down") }, host.log)
    }

    func testLatePongCannotSendCopyKeysAfterCancellation() throws {
        let (host, c) = try session(["--clip-on-copy", "new selection"])
        XCTAssertTrue(until(5) { c.state.canShareClipboard })
        host.freeze(true)
        defer { host.freeze(false) }
        let stopped = expectation(description: "copy cancelled before the host answered")
        c.link.copy { r in XCTAssertTrue(r.isEmpty); stopped.fulfill() }
        c.link.queue.sync {}
        Thread.sleep(forTimeInterval: 0.3)
        c.link.enterBackground()
        wait(for: [stopped], timeout: 1)
        c.link.enterForeground()
        host.freeze(false)
        XCTAssertEqual(copy(c)?.text, "new selection")
        // The reply can beat the log reader. Wait for both copies to switch off before counting their keys.
        XCTAssertTrue(until(5) { host.log.components(separatedBy: "ClipboardSwitch off").count - 1 >= 2 }, host.log)
        XCTAssertEqual(host.log.components(separatedBy: "Key usage=0x06 down").count - 1, 1, host.log)
    }

    func testCopyBlocksPasteAndStopsAtTheLockScreen() throws {
        let (host, c) = try session(["--lock-on-key"])
        XCTAssertTrue(until(5) { c.state.canShareClipboard })
        let stopped = expectation(description: "copy stopped")
        c.link.copy { r in XCTAssertTrue(r.isEmpty); stopped.fulfill() }
        XCTAssertTrue(until(5) { host.log.contains("Key usage=0x06 down") }, host.log)
        XCTAssertEqual(paste(c, .init(text: "while copying")), false)
        c.link.send(.key(0x14, down: true)); c.link.send(.key(0x14, down: false))
        XCTAssertTrue(until(5) { c.state.unlocksHere }, host.log)
        wait(for: [stopped], timeout: 2)
        XCTAssertTrue(c.state.inputReaches)
        XCTAssertFalse(c.state.canShareClipboard)
        XCTAssertEqual(paste(c, .init(text: "while locked")), false)
        XCTAssertTrue(until(5) { host.log.contains("ClipboardSwitch off") }, host.log)
        XCTAssertFalse(host.log.contains("Key usage=0x19 down"), host.log)
        c.link.send(.key(0x28, down: true)); c.link.send(.key(0x28, down: false))
        XCTAssertTrue(until(5) { c.state.canShareClipboard })
        XCTAssertEqual(paste(c, .init(text: "after unlock")), true)
    }

    // MARK: Pictures on the clipboard

    func testPastesAPicture() throws {
        let saved = try folder()
        let (host, c) = try session(["--clip-save", saved.path])
        XCTAssertTrue(until(5) { c.state.clipboardImages })
        let big = Self.png(1000, 1000, more: 3_000_000)
        XCTAssertEqual(paste(c, .init(png: big)), true)
        XCTAssertTrue(until(5) { host.log.contains("ClipboardSwitch off") }, host.log)
        XCTAssertEqual(try Data(contentsOf: saved.appendingPathComponent("clip-1.png")), big)
        let log = host.log
        let on = try XCTUnwrap(log.range(of: "ClipboardSwitch on")), png = try XCTUnwrap(log.range(of: "png \(big.count) bytes")), v = try XCTUnwrap(log.range(of: "Key usage=0x19 down"))
        XCTAssertTrue(on.lowerBound < png.lowerBound && png.lowerBound < v.lowerBound, log)
        // Text wins, as on the other computers.
        XCTAssertEqual(paste(c, .init(text: "words", png: Self.point)), true)
        XCTAssertTrue(until(5) { host.log.contains("'words'") }, host.log)
        XCTAssertFalse(FileManager.default.fileExists(atPath: saved.appendingPathComponent("clip-2.png").path))
    }

    func testPictureThatCantBePasted() throws {
        let (host, c) = try session(["--clip-max-bytes", "100000"])
        XCTAssertTrue(until(5) { c.state.clipboardImages })
        XCTAssertEqual(paste(c, .init(png: Self.png(10, 10, more: 100_000))), false)
        XCTAssertTrue(until(2) { c.notices.contains(ClipboardPayload.tooLarge) })
        XCTAssertEqual(paste(c, .init(png: Self.png(100_000, 100_000))), false)
        XCTAssertEqual(paste(c, .init(png: Data("GIF89a".utf8))), false)
        XCTAssertEqual(paste(c, .init()), false)
        XCTAssertFalse(host.log.contains("ClipboardSwitch"), "nothing was sent")
    }

    func testHostWithoutPictures() throws {
        let (host, c) = try session(["--clip-formats", "1"])
        XCTAssertTrue(until(5) { c.state.clipboard })
        XCTAssertFalse(c.state.clipboardImages)
        XCTAssertEqual(paste(c, .init(png: Self.point)), false)
        XCTAssertFalse(host.log.contains("ClipboardSwitch"))
        XCTAssertEqual(paste(c, .init(text: "x")), true)
    }

    func testCopiesAPicture() throws {
        let f = try folder(["p.png": Self.point])
        let (host, c) = try session(["--clip-png-on-copy", f.appendingPathComponent("p.png").path])
        XCTAssertTrue(until(5) { c.state.clipboard })
        let r = try XCTUnwrap(copy(c))
        XCTAssertEqual(r.png, Self.point)
        XCTAssertNil(r.text)
        XCTAssertFalse(r.isPrivate)
        XCTAssertTrue(until(5) { host.log.contains("ClipboardSwitch off") })
    }

    func testCopiesAPrivatePictureWithText() throws {
        let f = try folder(["p.png": Self.point])
        let (host, c) = try session(["--clip-png-on-copy", f.appendingPathComponent("p.png").path, "--clip-on-copy", "words", "--clip-concealed"])
        XCTAssertTrue(until(5) { c.state.clipboard })
        let r = try XCTUnwrap(copy(c))
        XCTAssertEqual(r.png, Self.point)
        XCTAssertEqual(r.text, "words")
        XCTAssertTrue(r.isPrivate, host.log)
    }

    func testPictureThatWouldFillTheMemory() throws {
        let f = try folder(["p.png": Self.png(100_000, 100_000)])
        let (host, c) = try session(["--clip-png-on-copy", f.appendingPathComponent("p.png").path])
        XCTAssertTrue(until(5) { c.state.clipboard })
        let r = try XCTUnwrap(copy(c))
        XCTAssertTrue(r.isEmpty)
        XCTAssertNotNil(r.problem, host.log)
    }

    func testCopyResult() {
        let text = ClipboardCopyResult(ClipboardData(text: "a", png: Self.png(0, 5)))
        XCTAssertEqual(text.text, "a")
        XCTAssertNil(text.png, "the text counts without the bad picture")
        XCTAssertNil(text.problem)
        let large = ClipboardCopyResult(ClipboardData(text: "a", png: Self.png(5, 5, more: ClipboardData.maxBytes)))
        XCTAssertTrue(large.isEmpty)
        XCTAssertNotNil(large.problem)
        XCTAssertTrue(ClipboardCopyResult(ClipboardData(privacy: .clear)).isEmpty)
    }

    #if canImport(ImageIO)
    /// Noise, which no PNG makes smaller, in a format of the camera.
    private func photo(_ w: Int, _ h: Int, orientation: Int = 1, type: String = "public.jpeg") throws -> Data {
        var pixels = random(w * h * 4)
        let c = try XCTUnwrap(pixels.withUnsafeMutableBytes { b in
            CGContext(data: b.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)?.makeImage()
        })
        let d = NSMutableData(), to = try XCTUnwrap(CGImageDestinationCreateWithData(d, type as CFString, 1, nil))
        CGImageDestinationAddImage(to, c, [kCGImagePropertyOrientation: orientation] as CFDictionary)
        XCTAssertTrue(CGImageDestinationFinalize(to))
        return d as Data
    }

    func testMakesAPNG() throws {
        let max = ClipboardData.maxBytes
        XCTAssertEqual(ClipboardImage.png(from: Self.point, maxBytes: max), Self.point, "a PNG stays as it is")
        let upright = try XCTUnwrap(ClipboardImage.png(from: photo(60, 40, orientation: 6), maxBytes: max)), size = ClipboardPNG.dimensions(upright)
        XCTAssertEqual(size?.width, 40)
        XCTAssertEqual(size?.height, 60)
        for type in ["public.jpeg", "public.png"] {
            let small = try XCTUnwrap(ClipboardImage.png(from: photo(600, 300, type: type), maxBytes: 100_000), type)
            XCTAssertLessThanOrEqual(small.count, 100_000)
            let s = try XCTUnwrap(ClipboardPNG.dimensions(small))
            XCTAssertEqual(Double(s.width) / Double(s.height), 2, accuracy: 0.05)
            XCTAssertGreaterThan(s.width, 150, "not smaller than it has to be")
        }
        XCTAssertNil(ClipboardImage.png(from: Data("no picture".utf8), maxBytes: max))
    }
    #endif

    // MARK: Files

    func testSendsFiles() throws {
        let there = try folder(), data = random(3_000_000)
        let here = try folder(["a.txt": Data("hello".utf8), "Photos/one.jpg": data, "Photos/empty": Data()])
        let (host, c) = try session(["--file-recv", there.path, "--file-delay-ms", "60"])
        XCTAssertTrue(until(5) { c.state.files?.sends == true })
        let held = try XCTUnwrap(OutgoingFiles.hold([here.appendingPathComponent("a.txt"), here.appendingPathComponent("Photos")]))
        let copies = held.folder.url
        c.link.sendFiles(held.urls, held: held.folder)
        XCTAssertTrue(until(15) { c.notices.contains("Sent 3 files to Test host") }, "\(c.notices)\n\(host.log)")
        XCTAssertEqual(try Data(contentsOf: there.appendingPathComponent("a.txt")), Data("hello".utf8))
        XCTAssertEqual(try Data(contentsOf: there.appendingPathComponent("Photos/one.jpg")), data)
        XCTAssertTrue(c.transfers.contains { $0.busy && $0.progress?.hasPrefix("Sending 3 files, ") == true }, "\(c.transfers)")
        XCTAssertTrue(until(5) { c.state.files == ViewerFiles.State(sends: true, gets: true) }, "\(String(describing: c.state.files))")
        withExtendedLifetime(held) {}
        XCTAssertFalse(c.log.contains { $0.contains("one.jpg") }, "the log names no files")
        XCTAssertTrue(FileManager.default.fileExists(atPath: copies.path), "the test still holds it")
    }

    func testCopiesGoAwayWithTheTransfer() throws {
        let there = try folder(), here = try folder(["a.txt": Data("hello".utf8)])
        let (host, c) = try session(["--file-recv", there.path])
        XCTAssertTrue(until(5) { c.state.files?.sends == true })
        let copies = try { () -> URL in
            let held = try XCTUnwrap(OutgoingFiles.hold([here.appendingPathComponent("a.txt")]))
            c.link.sendFiles(held.urls, held: held.folder)
            return held.folder.url
        }()
        XCTAssertTrue(until(10) { c.notices.contains("Sent 1 file to Test host") }, "\(c.notices)\n\(host.log)")
        XCTAssertTrue(until(5) { !FileManager.default.fileExists(atPath: copies.path) })
    }

    func testHoldsFiles() throws {
        let here = try folder(["a/x.txt": Data("1".utf8), "b/x.txt": Data("2".utf8)])
        let two = [here.appendingPathComponent("a/x.txt"), here.appendingPathComponent("b/x.txt")]
        let held = try XCTUnwrap(OutgoingFiles.hold(two))
        XCTAssertEqual(try held.urls.map { try Data(contentsOf: $0) }, [Data("1".utf8), Data("2".utf8)])
        XCTAssertEqual(held.urls.map(\.lastPathComponent), ["x.txt", "x.txt"])
        XCTAssertNil(try OutgoingFiles.hold(two, cancelled: { true }))
        XCTAssertThrowsError(try OutgoingFiles.hold([here.appendingPathComponent("gone.txt")])) { XCTAssertEqual("\($0)", "“gone.txt” can't be read, so nothing was sent.") }
    }

    func testReceivesFiles() throws {
        let data = random(2_000_000), there = try folder(["b.bin": data, "Notes/n.txt": Data("n".utf8)])
        let (host, c) = try session(["--file-delay-ms", "60", "--file-send", there.appendingPathComponent("b.bin").path, there.appendingPathComponent("Notes").path])
        XCTAssertTrue(until(15) { !c.received.isEmpty }, "\(c.notices)\n\(host.log)")
        XCTAssertEqual(Set(c.received[0].map(\.lastPathComponent)), ["b.bin", "Notes"])
        XCTAssertEqual(try Data(contentsOf: c.downloads.appendingPathComponent("b.bin")), data)
        XCTAssertTrue(c.transfers.contains { $0.progress?.hasPrefix("Receiving 2 files, ") == true }, "\(c.transfers)")
        let store = ReceivedFiles(directory: c.downloads.deletingLastPathComponent())
        XCTAssertTrue(store.isEmpty)
    }

    func testCancelsWhatArrives() throws {
        let there = try folder(["b.bin": random(8_000_000)])
        let (host, c) = try session(["--file-delay-ms", "150", "--file-send", there.appendingPathComponent("b.bin").path])
        XCTAssertTrue(until(10) { c.state.files?.progress != nil }, host.log)
        c.link.cancelFiles()
        XCTAssertTrue(until(10) { host.log.contains("receiver cancelled") }, host.log)
        XCTAssertTrue(until(5) { c.state.files?.busy == false })
        XCTAssertTrue(c.received.isEmpty)
        XCTAssertFalse(FileManager.default.fileExists(atPath: c.downloads.appendingPathComponent("b.bin").path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: c.downloads.appendingPathComponent(".glide-staging").path), "no half file stays")
    }

    func testCancelsWhatIsSent() throws {
        let there = try folder(), here = try folder(["b.bin": random(8_000_000)])
        let (host, c) = try session(["--file-recv", there.path, "--file-delay-ms", "150"])
        XCTAssertTrue(until(5) { c.state.files?.sends == true })
        c.link.sendFiles([here.appendingPathComponent("b.bin")])
        XCTAssertTrue(until(10) { c.state.files?.progress != nil }, host.log)
        c.link.cancelFiles()
        XCTAssertTrue(until(10) { host.log.contains("FileCancel for incoming") }, host.log)
        XCTAssertTrue(until(5) { c.state.files?.busy == false })
        XCTAssertFalse(c.notices.contains { $0.hasPrefix("Sent ") })
    }

    func testReceivingGoesOnAfterALostConnection() throws {
        let data = random(3_000_000), there = try folder(["b.bin": data])
        let (host, c) = try session(["--file-resume", "--file-drop-after", "1000000", "--file-delay-ms", "20", "--file-send", there.appendingPathComponent("b.bin").path])
        XCTAssertTrue(until(20) { !c.received.isEmpty }, "\(c.notices)\n\(host.log)")
        XCTAssertTrue(host.log.contains("goes on at file 0, byte "), host.log)
        XCTAssertTrue(c.notices.contains { $0.hasPrefix("File transfer paused") }, "\(c.notices)")
        XCTAssertEqual(try Data(contentsOf: c.downloads.appendingPathComponent("b.bin")), data)
    }

    func testSendingGoesOnAfterALostConnection() throws {
        let data = random(3_000_000), here = try folder(["b.bin": data]), there = try folder()
        let (host, c) = try session(["--file-recv", there.path, "--file-resume", "--file-drop-after", "1000000", "--file-delay-ms", "20"])
        XCTAssertTrue(until(5) { c.state.files?.sends == true })
        c.link.sendFiles([here.appendingPathComponent("b.bin")])
        XCTAssertTrue(until(20) { c.notices.contains("Sent 1 file to Test host") }, "\(c.notices)\n\(host.log)")
        XCTAssertTrue(host.log.contains("goes on at file 0, byte "), host.log)
        XCTAssertEqual(try Data(contentsOf: there.appendingPathComponent("b.bin")), data)
    }

    func testLeavingEndsTransfers() throws {
        let there = try folder(["b.bin": random(8_000_000)])
        let (host, c) = try session(["--file-resume", "--file-delay-ms", "150", "--file-send", there.appendingPathComponent("b.bin").path])
        XCTAssertTrue(until(10) { c.state.files?.progress != nil }, host.log)
        let said = c.notices.count
        c.link.close()
        XCTAssertTrue(until(5) { !FileManager.default.fileExists(atPath: c.downloads.appendingPathComponent(".glide-staging").path) }, "no half file stays")
        XCTAssertFalse(until(0.3) { c.notices.count > said }, "whoever left isn't told")
    }

    // MARK: Folders

    func testLooksThroughFolders() throws {
        let data = random(400_000), top = try folder(["Pictures/one.jpg": data, "Pictures/two.jpg": Data("2".utf8), "note.txt": Data("n".utf8), ".hidden": Data()])
        let (host, c) = try session(["--folders", top.path])
        XCTAssertTrue(until(5) { c.state.files?.shows == true })
        XCTAssertEqual(c.state.files?.downloads, true)
        XCTAssertFalse(host.log.contains("folders: <-"), "nothing is asked before somebody looks")

        let b = FileBrowser(peer: "Test host")
        c.link.browse(b)
        XCTAssertTrue(untilShown(5) { b.entries.count == 2 && !b.loading }, host.log)
        XCTAssertEqual(b.entries.map(\.name), ["Pictures", "note.txt"])
        b.showsHidden = true
        XCTAssertTrue(untilShown(5) { b.entries.count == 3 }, host.log)
        b.open(b.entries[0])
        XCTAssertTrue(untilShown(5) { b.entries.map(\.name) == ["one.jpg", "two.jpg"] }, host.log)
        XCTAssertEqual(b.entries[0].size, 400_000)

        // Down.
        let got = Box<[URL]?>(nil), done = expectation(description: "downloaded")
        b.get([b.entries[0].id], into: c.downloads) { got.value = $0; done.fulfill() }
        wait(for: [done], timeout: 10)
        XCTAssertEqual(got.value?.map(\.lastPathComponent), ["one.jpg"])
        XCTAssertEqual(try Data(contentsOf: c.downloads.appendingPathComponent("one.jpg")), data)
        XCTAssertTrue(until(5) { c.received.count == 1 })

        // Up, into the folder that is open.
        let here = try folder(["up.txt": Data("up".utf8)])
        c.link.sendFiles([here.appendingPathComponent("up.txt")], into: try XCTUnwrap(b.putting()))
        XCTAssertTrue(until(10) { c.notices.contains("Sent 1 file to Test host") }, "\(c.notices)\n\(host.log)")
        XCTAssertEqual(try Data(contentsOf: top.appendingPathComponent("Pictures/up.txt")), Data("up".utf8))

        // A new folder, and then the sheet closes.
        b.makeFolder("New")
        XCTAssertTrue(untilShown(5) { b.entries.contains { $0.name == "New" } }, host.log)
        c.link.stopBrowsing()
        XCTAssertNil(b.folder)
    }

    func testFoldersAfterALostConnection() throws {
        let top = try folder(["Pictures/one.jpg": Data("1".utf8)])
        let (host, c) = try session(["--folders", top.path])
        XCTAssertTrue(until(5) { c.state.files?.shows == true })
        let b = FileBrowser(peer: "Test host")
        c.link.browse(b)
        XCTAssertTrue(untilShown(5) { b.entries.count == 1 && !b.loading }, host.log)
        b.open(b.entries[0])
        XCTAssertTrue(untilShown(5) { b.entries.first?.name == "one.jpg" }, host.log)
        host.stop()
        XCTAssertTrue(untilShown(5) { b.problem != nil })
        let lost = Box<Bool>(false)
        b.get([b.entries.first?.id ?? 1], into: c.downloads) { lost.value = $0 == nil }
        XCTAssertTrue(lost.value, "nothing can be fetched without a connection")
        try host.run()
        XCTAssertTrue(untilShown(20) { b.problem == nil && b.entries.first?.name == "one.jpg" }, "\(b.problem ?? "")\n\(host.log)")
        XCTAssertEqual(b.path.map(\.name), [top.lastPathComponent, "Pictures"], "where it was")
    }

    // MARK: What was received

    func testReceivedFiles() throws {
        let store = ReceivedFiles(directory: try folder())
        XCTAssertTrue(store.isEmpty)
        try store.prepare()
        #if !os(Linux)
        XCTAssertEqual(try store.folder.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup, true)
        #endif
        try Data("12345".utf8).write(to: store.folder.appendingPathComponent("a.txt"))
        try FileManager.default.createDirectory(at: store.folder.appendingPathComponent("Folder/in"), withIntermediateDirectories: true)
        try Data("123".utf8).write(to: store.folder.appendingPathComponent("Folder/in/b.txt"))
        try FileManager.default.createDirectory(at: store.folder.appendingPathComponent(".glide-staging"), withIntermediateDirectories: true)
        let all = store.all()
        XCTAssertEqual(Set(all.map(\.name)), ["a.txt", "Folder"])
        XCTAssertEqual(all.first { $0.name == "a.txt" }?.bytes, 5)
        XCTAssertEqual(all.first { $0.name == "Folder" }.map { $0.isFolder && $0.bytes >= 3 }, true)
        let other = try folder(["x": Data()]).appendingPathComponent("x")
        try store.delete(.init(url: other, isFolder: false, bytes: 0, date: Date()))
        XCTAssertTrue(FileManager.default.fileExists(atPath: other.path), "only what is in the folder")
        for i in all { try store.delete(i) }
        XCTAssertTrue(store.isEmpty)
    }

    func testWords() {
        let u = URL(fileURLWithPath: "/secret name.txt")
        XCTAssertNil(FileWords.text(.received(files: 1, bytes: 1, items: [u]), "PC"))
        XCTAssertNil(FileWords.text(.started(incoming: true, files: 2, bytes: 5), "PC"), "the progress says so")
        XCTAssertEqual(FileWords.text(.sent(files: 2, bytes: 5), "PC"), "Sent 2 files to PC")
        XCTAssertFalse(ViewerFiles.Notice.received(files: 1, bytes: 1, items: [u]).logText.contains("secret"))
    }
}
