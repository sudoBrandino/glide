import AppKit
import GlideCore
import SwiftUI

/// Glide's brand colors and vector menu-bar glyphs (synced with brand/tokens.json).
enum Brand {
    /// Signal Ultramarine (#4F7DFF dark / #2450E0 light), matching brand/tokens.json.
    static let accentNSColor = NSColor(name: NSColor.Name("GlideAccent")) { appearance in
        if appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua {
            return NSColor(srgbRed: 0x4F / 255.0, green: 0x7D / 255.0, blue: 0xFF / 255.0, alpha: 1)
        }
        return NSColor(srgbRed: 0x24 / 255.0, green: 0x50 / 255.0, blue: 0xE0 / 255.0, alpha: 1)
    }

    static var accentColor: Color { Color(nsColor: accentNSColor) }

    /// Template-rendered menu-bar icon for each host state (18x18 pt, adapts to light/dark menu bars).
    /// Outer display bezel stays constant; the inner gliding ribbon indicates live state.
    static func menuBarIcon(for phase: HostStatus.Phase, accessibilityDescription: String) -> NSImage {
        let size = NSSize(width: 18, height: 18)
        let img = NSImage(size: size, flipped: true) { _ in
            guard let ctx = NSGraphicsContext.current?.cgContext else { return false }
            ctx.saveGState()
            // Map the 128x128 brand coordinate grid into 18x18 pt (0.5 pt optical padding).
            ctx.translateBy(x: 0.5, y: 0.5)
            ctx.scaleBy(x: 17.0 / 128.0, y: 17.0 / 128.0)
            ctx.setStrokeColor(NSColor.black.cgColor)
            ctx.setFillColor(NSColor.black.cgColor)
            ctx.setLineCap(.round)
            ctx.setLineJoin(.round)

            let strokeW: CGFloat = 15.5
            ctx.setLineWidth(strokeW)

            switch phase {
            case .idle:
                // Open display bezel waiting for a viewer to connect.
                let bezel = CGMutablePath()
                bezel.move(to: CGPoint(x: 103, y: 27))
                bezel.addLine(to: CGPoint(x: 42, y: 27))
                bezel.addCurve(to: CGPoint(x: 20, y: 49), control1: CGPoint(x: 26, y: 27), control2: CGPoint(x: 20, y: 33))
                bezel.addLine(to: CGPoint(x: 20, y: 79))
                bezel.addCurve(to: CGPoint(x: 42, y: 101), control1: CGPoint(x: 20, y: 95), control2: CGPoint(x: 26, y: 101))
                bezel.addLine(to: CGPoint(x: 96, y: 101))
                ctx.addPath(bezel)
                ctx.strokePath()

            case .connected:
                // Full Twin-Ribbon Display G: bezel + locked-in gliding corner ribbon.
                strokeBaseBezel(ctx)
                let ribbon = CGMutablePath()
                ribbon.move(to: CGPoint(x: 58, y: 64))
                ribbon.addLine(to: CGPoint(x: 95, y: 64))
                ribbon.addCurve(to: CGPoint(x: 108, y: 77), control1: CGPoint(x: 103, y: 64), control2: CGPoint(x: 108, y: 69))
                ribbon.addLine(to: CGPoint(x: 108, y: 87))
                ribbon.addCurve(to: CGPoint(x: 95, y: 101), control1: CGPoint(x: 108, y: 95), control2: CGPoint(x: 103, y: 101))
                ctx.addPath(ribbon)
                ctx.strokePath()

            case .dialing:
                // Bezel + connection indicator dot inside the aperture.
                strokeBaseBezel(ctx)
                ctx.fillEllipse(in: CGRect(x: 77, y: 63, width: 22, height: 22))

            case .paused:
                // Bezel + two crisp vertical pause bars.
                strokeBaseBezel(ctx)
                ctx.setLineWidth(14)
                ctx.move(to: CGPoint(x: 78, y: 62))
                ctx.addLine(to: CGPoint(x: 78, y: 96))
                ctx.move(to: CGPoint(x: 104, y: 62))
                ctx.addLine(to: CGPoint(x: 104, y: 96))
                ctx.strokePath()

            case .error:
                // Bezel + exclamation mark inside the aperture.
                strokeBaseBezel(ctx)
                ctx.setLineWidth(14)
                ctx.move(to: CGPoint(x: 92, y: 54))
                ctx.addLine(to: CGPoint(x: 92, y: 79))
                ctx.strokePath()
                ctx.fillEllipse(in: CGRect(x: 84.5, y: 92.5, width: 15, height: 15))
            }

            ctx.restoreGState()
            return true
        }
        img.isTemplate = true
        img.accessibilityDescription = accessibilityDescription
        return img
    }

    private static func strokeBaseBezel(_ ctx: CGContext) {
        let bezel = CGMutablePath()
        bezel.move(to: CGPoint(x: 103, y: 27))
        bezel.addLine(to: CGPoint(x: 42, y: 27))
        bezel.addCurve(to: CGPoint(x: 20, y: 49), control1: CGPoint(x: 26, y: 27), control2: CGPoint(x: 20, y: 33))
        bezel.addLine(to: CGPoint(x: 20, y: 79))
        bezel.addCurve(to: CGPoint(x: 42, y: 101), control1: CGPoint(x: 20, y: 95), control2: CGPoint(x: 26, y: 101))
        bezel.addLine(to: CGPoint(x: 72, y: 101))
        ctx.addPath(bezel)
        ctx.strokePath()
    }
}
