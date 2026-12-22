import GlideCore
import Testing
@testable import glide_host

@Suite struct CaptureRateTests {
    let full = VideoPipeline.Options(displayID: 1, mode: .hybrid, codec: .hevc, fps: 120, bitrateKbps: 0, maxWidth: 3840)

    @Test func rateOnly() {
        var capped = full
        capped.adaptiveFps = 60
        #expect(capped.changesOnlyRate(from: full))
        #expect(full.changesOnlyRate(from: capped))
        var manual = full
        manual.fps = 60
        #expect(manual.changesOnlyRate(from: capped))
        #expect(manual.changesOnlyRate(from: full))
        #expect(!full.changesOnlyRate(from: full))
        for change: (inout VideoPipeline.Options) -> Void in [
            { $0.mode = .sharp }, { $0.codec = .h264 }, { $0.displayID = 2 },
            { $0.maxWidth = 2560 }, { $0.adaptiveCap = 2560 }, { $0.bitrateKbps = 5000 }
        ] {
            var other = capped
            change(&other)
            #expect(!other.changesOnlyRate(from: full))
            #expect(!full.changesOnlyRate(from: other))
        }
    }

    @Test func ceiling() {
        var opts = full
        #expect(opts.ceiling(width: 3840, height: 2160, chroma: .yuv420) == 199_065_600)
        opts.adaptiveFps = 60
        #expect(opts.ceiling(width: 3840, height: 2160, chroma: .yuv420) == 99_532_800)
        #expect(opts.ceiling(width: 5120, height: 2880, chroma: .yuv444) == 221_184_000)
        opts.adaptiveFps = nil
        #expect(opts.ceiling(width: 5120, height: 2880, chroma: .yuv444) == 250_000_000)
        opts.bitrateKbps = 12_345
        #expect(opts.ceiling(width: 3840, height: 2160, chroma: .yuv420) == 12_345_000)
        opts.adaptiveFps = 60
        #expect(opts.ceiling(width: 3840, height: 2160, chroma: .yuv420) == 12_345_000)
    }
}
