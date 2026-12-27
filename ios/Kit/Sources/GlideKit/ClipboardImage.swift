#if canImport(ImageIO)
import CoreGraphics
import Foundation
import GlideCore
import ImageIO

/// A picture from this device's clipboard as the PNG that goes to the other computer (PROTOCOL.md §5).
public enum ClipboardImage {
    /// The longer side of a picture that isn't a PNG yet. A photo is that large.
    static let longest = 4096

    /// A PNG that fits stays as it is. Anything else is made one, upright, and smaller until it fits. nil: not a picture.
    /// Takes a moment.
    public static func png(from data: Data, maxBytes: Int) -> Data? {
        if data.count <= maxBytes, ClipboardPNG.refusal(data) == nil { return data }
        guard let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary),
              let p = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let w = p[kCGImagePropertyPixelWidth] as? Int, let h = p[kCGImagePropertyPixelHeight] as? Int, w > 0, h > 0 else { return nil }
        var side = min(max(w, h), longest)
        for _ in 0..<6 {
            guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [
                kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceCreateThumbnailWithTransform: true,
                kCGImageSourceThumbnailMaxPixelSize: side, kCGImageSourceShouldCacheImmediately: true,
            ] as CFDictionary), let png = encoded(image) else { return nil }
            if png.count <= maxBytes { return png }
            // A PNG grows about like the number of its pixels.
            side = Int(Double(side) * min((Double(maxBytes) / Double(png.count)).squareRoot() * 0.95, 0.9))
            guard side > 0 else { return nil }
        }
        return nil
    }

    private static func encoded(_ image: CGImage) -> Data? {
        let d = NSMutableData()
        guard let to = CGImageDestinationCreateWithData(d, "public.png" as CFString, 1, nil) else { return nil }
        CGImageDestinationAddImage(to, image, nil)
        return CGImageDestinationFinalize(to) ? d as Data : nil
    }
}
#endif
