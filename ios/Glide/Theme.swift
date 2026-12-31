import SwiftUI
import UIKit

extension View {
    /// Apply inside the control so the whole label responds, including the space around its words or symbol.
    func touchTarget() -> some View {
        frame(minWidth: 44, minHeight: 44).contentShape(Rectangle())
    }
}

/// Glide's colors (brand/tokens.json).
enum Theme {
    static let accent = color(dark: 0x4F7DFF, light: 0x2450E0)
    // Use the deeper blue in dark mode when the label is white.
    static let actionFill = color(dark: 0x3A64E6, light: 0x2450E0)

    // The pages: plain black or white, so that a picture grows without a change of room.
    static let page = color(dark: 0x000000, light: 0xFFFFFF)
    static let ink = color(dark: 0xFFFFFF, light: 0x000000)
    static let faint = color(dark: 0x98989F, light: 0x63636A)
    static let quiet = color(dark: 0x1F1F22, light: 0xEDEDF0)
    static let ribbonBack = color(dark: 0x0D1220, light: 0xF1F3F8)
    static let ribbonFrame = color(dark: 0x1A2236, light: 0xDFE4EE)
    static let ribbonBlade = color(dark: 0x28428C, light: 0xC9D5F5)

    static func color(dark: UInt32, light: UInt32) -> Color { Color(uiColor: UIColor { $0.userInterfaceStyle == .dark ? rgb(dark) : rgb(light) }) }

    private static func rgb(_ v: UInt32) -> UIColor {
        UIColor(red: CGFloat(v >> 16 & 0xFF) / 255, green: CGFloat(v >> 8 & 0xFF) / 255, blue: CGFloat(v & 0xFF) / 255, alpha: 1)
    }
}

/// The two ribbons of the logo.
struct GlideMark: View {
    var frame: Color, blade: Color
    var body: some View {
        Canvas { c, size in
            let k = min(size.width, size.height) / 128
            var one = Path(), two = Path()
            one.move(to: CGPoint(x: 103, y: 27))
            one.addLine(to: CGPoint(x: 42, y: 27))
            one.addCurve(to: CGPoint(x: 20, y: 49), control1: CGPoint(x: 26, y: 27), control2: CGPoint(x: 20, y: 33))
            one.addLine(to: CGPoint(x: 20, y: 79))
            one.addCurve(to: CGPoint(x: 42, y: 101), control1: CGPoint(x: 20, y: 95), control2: CGPoint(x: 26, y: 101))
            one.addLine(to: CGPoint(x: 72, y: 101))
            two.move(to: CGPoint(x: 58, y: 64))
            two.addLine(to: CGPoint(x: 95, y: 64))
            two.addCurve(to: CGPoint(x: 108, y: 77), control1: CGPoint(x: 103, y: 64), control2: CGPoint(x: 108, y: 69))
            two.addLine(to: CGPoint(x: 108, y: 87))
            two.addCurve(to: CGPoint(x: 95, y: 101), control1: CGPoint(x: 108, y: 95), control2: CGPoint(x: 103, y: 101))
            c.scaleBy(x: k, y: k)
            let style = StrokeStyle(lineWidth: 14.5, lineCap: .round, lineJoin: .round)
            c.stroke(one, with: .color(frame), style: style)
            c.stroke(two, with: .color(blade), style: style)
        }
        .accessibilityHidden(true)
    }
}
