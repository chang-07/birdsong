import SwiftUI
import UIKit

// Colors from the Mac app's default themes (`crates/app/src/theme.rs`): White for
// light mode and Black for dark mode, with the same one-accent rule. The accent marks
// unread items, focus, your own bubbles and the assistant.

extension UIColor {
    convenience init(hex: UInt32, alpha: CGFloat = 1) {
        self.init(red: CGFloat((hex >> 16) & 0xFF) / 255, green: CGFloat((hex >> 8) & 0xFF) / 255,
                  blue: CGFloat(hex & 0xFF) / 255, alpha: alpha)
    }
}

extension Color {
    init(hex: UInt32, opacity: Double = 1) {
        self.init(.sRGB, red: Double((hex >> 16) & 0xFF) / 255, green: Double((hex >> 8) & 0xFF) / 255,
                  blue: Double(hex & 0xFF) / 255, opacity: opacity)
    }

    /// A color that follows light and dark mode.
    static func dynamic(light: UInt32, dark: UInt32, lightAlpha: CGFloat = 1, darkAlpha: CGFloat = 1) -> Color {
        Color(uiColor: UIColor { traits in
            traits.userInterfaceStyle == .dark ? UIColor(hex: dark, alpha: darkAlpha) : UIColor(hex: light, alpha: lightAlpha)
        })
    }
}

/// The Mac's surface and text colors.
enum Palette {
    static let page = Color.dynamic(light: 0xFFFFFF, dark: 0x111114)
    static let sidebar = Color.dynamic(light: 0xF3F3F5, dark: 0x0B0B0D)
    static let field = Color.dynamic(light: 0xF5F5F7, dark: 0x18181C)
    static let raised = Color.dynamic(light: 0xFFFFFF, dark: 0x17171B)
    static let muted = Color.dynamic(light: 0xEFEFF2, dark: 0x1D1D22)
    static let text = Color.dynamic(light: 0x17171A, dark: 0xEDEDF0)
    static let text2 = Color.dynamic(light: 0x4A4A53, dark: 0xB4B4BE)
    static let text3 = Color.dynamic(light: 0x5E5E69, dark: 0x9494A0)
    /// Timestamps. Dark value chosen by the Mac for 4.5:1 contrast.
    static let text4 = Color.dynamic(light: 0x6A6A75, dark: 0x888892)
    static let border = Color.dynamic(light: 0x000000, dark: 0xFFFFFF, lightAlpha: 0.11, darkAlpha: 0.10)
    static let divider = Color.dynamic(light: 0x000000, dark: 0xFFFFFF, lightAlpha: 0.07, darkAlpha: 0.06)
    static let bubbleIn = Color.dynamic(light: 0xEFEFF2, dark: 0x1D1D22)
    static let amber = Color.dynamic(light: 0xA0570A, dark: 0xF2A94A)
    static let live = Color.dynamic(light: 0x15803D, dark: 0x3ECF8E)
    static let destructive = Color.dynamic(light: 0xC62828, dark: 0xF47C7C)
}

enum AppearanceChoice: String, CaseIterable, Identifiable, Sendable {
    case system, light, dark

    var id: String { rawValue }

    var label: String {
        switch self {
        case .system: "System"
        case .light: "Light"
        case .dark: "Dark"
        }
    }

    var colorScheme: ColorScheme? {
        switch self {
        case .system: nil
        case .light: .light
        case .dark: .dark
        }
    }
}

/// The Mac's seven accents (`crates/app/src/appearance.rs`), light and dark values.
enum AccentChoice: String, CaseIterable, Identifiable, Sendable {
    case sky, blue, teal, green, orange, pink, mono

    var id: String { rawValue }

    var label: String { rawValue.prefix(1).uppercased() + rawValue.dropFirst() }

    var color: Color {
        switch self {
        case .sky: .dynamic(light: 0x0B7499, dark: 0x55BDE0)
        case .blue: .dynamic(light: 0x0A6BEE, dark: 0x3B8EFF)
        case .teal: .dynamic(light: 0x0D8073, dark: 0x2DC2B4)
        case .green: .dynamic(light: 0x11833C, dark: 0x3CCB7F)
        case .orange: .dynamic(light: 0xC34B0A, dark: 0xFF8A3D)
        case .pink: .dynamic(light: 0xD03269, dark: 0xF0679A)
        case .mono: .dynamic(light: 0x17171A, dark: 0xEDEDF0)
        }
    }

    /// Your own bubbles: a soft fill of the accent, as on the Mac.
    var bubbleOut: Color {
        switch self {
        case .sky: .dynamic(light: 0xD9EFF7, dark: 0x123847)
        case .blue: .dynamic(light: 0xDCE9FD, dark: 0x13294A)
        case .teal: .dynamic(light: 0xD8F0EC, dark: 0x0F3631)
        case .green: .dynamic(light: 0xDAF0E1, dark: 0x113520)
        case .orange: .dynamic(light: 0xFBE5D8, dark: 0x40230F)
        case .pink: .dynamic(light: 0xF9DDE7, dark: 0x3F1726)
        case .mono: .dynamic(light: 0xE4E4E8, dark: 0x2A2A30)
        }
    }
}

extension EnvironmentValues {
    @Entry var accent: AccentChoice = .sky
}

/// A person's tint, as the Mac's avatar shows it (`sender_tint`): a stable hue from the handle.
enum SenderTint {
    static func hue(_ handle: String) -> Double {
        var hash: UInt32 = 2_166_136_261
        for b in handle.utf8 { hash = (hash ^ UInt32(b)) &* 16_777_619 }
        return Double(hash % 360) / 360
    }

    static func fill(_ handle: String, dark: Bool) -> Color {
        dark ? Color(hue: hue(handle), saturation: 0.45, brightness: 0.30)
            : Color(hue: hue(handle), saturation: 0.18, brightness: 0.96)
    }

    static func text(_ handle: String, dark: Bool) -> Color {
        dark ? Color(hue: hue(handle), saturation: 0.35, brightness: 0.92)
            : Color(hue: hue(handle), saturation: 0.6, brightness: 0.42)
    }
}
