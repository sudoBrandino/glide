import AppKit
import CoreVideo
import CryptoKit
import Foundation
import GlideCore
import Testing
@testable import glide_host

/// What a session leaves behind once its window is closed.
@Suite(.serialized) struct SessionMemoryTests {
    /// Memory of this process as Activity Monitor counts it, in MB.
    private static func footprint() -> Double {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<natural_t>.size)
        let r = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count) }
        }
        return r == KERN_SUCCESS ? Double(info.phys_footprint) / 1_048_576 : 0
    }

    /// A 4K picture, as the decoder makes them: 32 MB.
    private static func picture() throws -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        let attrs = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary
        #expect(CVPixelBufferCreate(nil, 3840, 2160, kCVPixelFormatType_32BGRA, attrs, &pb) == kCVReturnSuccess)
        let p = try #require(pb)
        CVPixelBufferLockBaseAddress(p, [])
        memset(CVPixelBufferGetBaseAddress(p)!, 0x55, CVPixelBufferGetDataSize(p))
        CVPixelBufferUnlockBaseAddress(p, [])
        return p
    }

    private final class Gone { weak var session: ViewerSession? }

    /// One session that shows a few pictures, and is then closed.
    @MainActor private static func session() throws -> Gone {
        let gone = Gone()
        try autoreleasepool {
            // Nothing listens there: it opens its window and tries to connect.
            let s = ViewerSession(target: ViewerTarget(host: "127.0.0.1", port: 9), connectionID: nil, label: "PC", identity: .init(),
                                  remap: false, forcePair: false, fullscreen: false, settings: ViewerConfig(), platform: "windows", kind: .windows)
            gone.session = s
            s.start()
            let video = try #require(s.window.contentView?.subviews.compactMap { $0 as? VideoView }.first)
            for _ in 0..<3 { video.show(try picture()) }
            s.close()
        }
        return gone
    }

    @MainActor @Test func aClosedSessionGivesItsMemoryBack() async throws {
        _ = NSApplication.shared
        var closed = [try Self.session()]  // the first one also loads what stays: frameworks, fonts
        try await Task.sleep(for: .seconds(2))
        let before = Self.footprint()
        for _ in 0..<6 {
            closed.append(try Self.session())
            try await Task.sleep(for: .milliseconds(300))
        }
        var after = Self.footprint()
        for _ in 0..<40 where after > before + 30 || closed.contains(where: { $0.session != nil }) {
            try await Task.sleep(for: .milliseconds(250))
            after = Self.footprint()
        }
        print(String(format: "memory: %.0f MB after one session, %.0f MB after seven", before, after))
        #expect(!closed.contains { $0.session != nil }, "closed, but still in memory")
        // One picture that each of them kept would be 190 MB.
        #expect(after < before + 60, "\(before) MB before, \(after) MB after six more sessions")
    }
}
