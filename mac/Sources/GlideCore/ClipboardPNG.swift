import Foundation

/// Untrusted PNG validation, done before anything decodes the image (decompression bombs).
public enum ClipboardPNG {
    /// Largest image accepted from the peer: 64 Mpx (= 256 MB RGBA), same as the Windows viewer.
    public static let maxPixels = 64 << 20

    /// Width/height from the PNG signature + IHDR (which must be the first chunk). Nil if the data
    /// is not a well-formed PNG header.
    public static func dimensions(_ d: Data) -> (width: Int, height: Int)? {
        let b = [UInt8](d.prefix(33))
        let sig: [UInt8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
        guard b.count == 33, Array(b[0..<8]) == sig else { return nil }
        let be = { (o: Int) -> Int in Int(b[o]) << 24 | Int(b[o + 1]) << 16 | Int(b[o + 2]) << 8 | Int(b[o + 3]) }
        guard be(8) == 13, b[12...15].elementsEqual("IHDR".utf8) else { return nil }
        return (be(16), be(20))
    }

    /// Nil if acceptable, else why not.
    public static func refusal(_ d: Data) -> String? {
        guard let (w, h) = dimensions(d) else { return "received image is not a PNG, ignored" }
        if w == 0 || h == 0 { return "received PNG has an empty size, ignored" }
        if w > maxPixels || h > maxPixels || w * h > maxPixels { return "received PNG is too large (\(w)x\(h) > \(maxPixels >> 20) Mpx), ignored" }
        return nil
    }
}
