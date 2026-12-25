import SwiftUI
import UIKit

/// Glide's colors (brand/tokens.json).
enum Theme {
    static let background = color(dark: 0x080B11, light: 0xF7F8FC)
    static let surface = color(dark: 0x0F141F, light: 0xFFFFFF)
    static let subtle = color(dark: 0x161D2B, light: 0xEEF1F7)
    static let elevated = color(dark: 0x1C2436, light: 0xE6EAF3)
    static let border = color(dark: 0x222B3D, light: 0xD8DFEB)
    static let text = color(dark: 0xF5F7FA, light: 0x0B101B)
    static let muted = color(dark: 0x9AA5B8, light: 0x47546B)
    static let accent = color(dark: 0x4F7DFF, light: 0x2450E0)
    static let warning = color(dark: 0xF59E0B, light: 0xB45309)
    static let danger = color(dark: 0xF87171, light: 0xDC2626)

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
    var frame = Theme.text, blade = Theme.accent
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

/// The filled button of a card or form.
struct PrimaryButton: ButtonStyle {
    @Environment(\.isEnabled) private var enabled
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.body.weight(.semibold))
            .frame(maxWidth: .infinity, minHeight: 48)
            .background(Theme.accent.opacity(configuration.isPressed ? 0.75 : 1), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .foregroundStyle(.white)
            .opacity(enabled ? 1 : 0.4)
            .contentShape(Rectangle())
    }
}

struct SecondaryButton: ButtonStyle {
    @Environment(\.isEnabled) private var enabled
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.body.weight(.medium))
            .frame(maxWidth: .infinity, minHeight: 48)
            .background(configuration.isPressed ? Theme.elevated : Theme.subtle, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .foregroundStyle(Theme.text)
            .opacity(enabled ? 1 : 0.4)
            .contentShape(Rectangle())
    }
}
