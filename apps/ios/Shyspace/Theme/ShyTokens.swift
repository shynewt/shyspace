// Generated from apps/desktop/src/styles.css by tools/design-tokens/export.mjs. Don't edit; run the script.
import SwiftUI

nonisolated struct ShyColors: Sendable {
    let bg: Color
    let surface: Color
    let surface2: Color
    let surface3: Color
    let border: Color
    let text: Color
    let textMuted: Color
    let textFaint: Color
    let textDecorative: Color
    let danger: Color
    let dangerText: Color
    let success: Color
    let successText: Color
    let warning: Color
    let warningText: Color
}

nonisolated struct ShyAccentColors: Sendable {
    let accent: Color
    let accentStrong: Color
    let accentSoft: Color
    let accentText: Color
    let onAccent: Color
}

nonisolated enum ShyPalette: String, CaseIterable, Sendable {
    case shy
    case paper
    case fjord
    case moss
    case dusk
    case contrast

    var light: ShyColors {
        switch self {
        case .shy:
            ShyColors(
                bg: Color(rgb: 0xF7F6F3),
                surface: Color(rgb: 0xFFFFFF),
                surface2: Color(rgb: 0xF0EEE9),
                surface3: Color(rgb: 0xE7E4DD),
                border: Color(rgb: 0xE4E1DA),
                text: Color(rgb: 0x22201C),
                textMuted: Color(rgb: 0x68645D),
                textFaint: Color(rgb: 0x6D6A63),
                textDecorative: Color(rgb: 0xA29E95),
                danger: Color(rgb: 0xB33A4E),
                dangerText: Color(rgb: 0xB33A4E),
                success: Color(rgb: 0x2F9E6A),
                successText: Color(rgb: 0x247951),
                warning: Color(rgb: 0xC98A12),
                warningText: Color(rgb: 0x8F620D)
            )
        case .paper:
            ShyColors(
                bg: Color(rgb: 0xF6F1E7),
                surface: Color(rgb: 0xFDF9F1),
                surface2: Color(rgb: 0xEEE6D6),
                surface3: Color(rgb: 0xEADFCB),
                border: Color(rgb: 0xE2D8C4),
                text: Color(rgb: 0x2B241A),
                textMuted: Color(rgb: 0x6B5F4C),
                textFaint: Color(rgb: 0x706455),
                textDecorative: Color(rgb: 0x998B79),
                danger: Color(rgb: 0xB33A4E),
                dangerText: Color(rgb: 0xA8344A),
                success: Color(rgb: 0x2F9E6A),
                successText: Color(rgb: 0x21734E),
                warning: Color(rgb: 0xC98A12),
                warningText: Color(rgb: 0x895C0D)
            )
        case .fjord:
            ShyColors(
                bg: Color(rgb: 0xF2F5F8),
                surface: Color(rgb: 0xFFFFFF),
                surface2: Color(rgb: 0xE8EDF2),
                surface3: Color(rgb: 0xDEE5EC),
                border: Color(rgb: 0xD9E0E8),
                text: Color(rgb: 0x1D2733),
                textMuted: Color(rgb: 0x56657A),
                textFaint: Color(rgb: 0x5C6B7F),
                textDecorative: Color(rgb: 0x8391A5),
                danger: Color(rgb: 0xB33A4E),
                dangerText: Color(rgb: 0xB33A4E),
                success: Color(rgb: 0x2F9E6A),
                successText: Color(rgb: 0x237750),
                warning: Color(rgb: 0xC98A12),
                warningText: Color(rgb: 0x8D600D)
            )
        case .moss:
            ShyColors(
                bg: Color(rgb: 0xF2F4EF),
                surface: Color(rgb: 0xFCFDFA),
                surface2: Color(rgb: 0xE8EBE3),
                surface3: Color(rgb: 0xE1E5DA),
                border: Color(rgb: 0xD9DED1),
                text: Color(rgb: 0x1F261D),
                textMuted: Color(rgb: 0x5A6656),
                textFaint: Color(rgb: 0x606B5C),
                textDecorative: Color(rgb: 0x869381),
                danger: Color(rgb: 0xB33A4E),
                dangerText: Color(rgb: 0xB33A4E),
                success: Color(rgb: 0x2F9E6A),
                successText: Color(rgb: 0x22754F),
                warning: Color(rgb: 0xC98A12),
                warningText: Color(rgb: 0x8B5E0D)
            )
        case .dusk:
            ShyColors(
                bg: Color(rgb: 0xF4F2F7),
                surface: Color(rgb: 0xFDFCFE),
                surface2: Color(rgb: 0xEBE8F0),
                surface3: Color(rgb: 0xE3DFEA),
                border: Color(rgb: 0xDDD8E6),
                text: Color(rgb: 0x251F2E),
                textMuted: Color(rgb: 0x635A70),
                textFaint: Color(rgb: 0x6D647A),
                textDecorative: Color(rgb: 0x938BA0),
                danger: Color(rgb: 0xB33A4E),
                dangerText: Color(rgb: 0xB33A4E),
                success: Color(rgb: 0x2F9E6A),
                successText: Color(rgb: 0x22754F),
                warning: Color(rgb: 0xC98A12),
                warningText: Color(rgb: 0x8B5E0D)
            )
        case .contrast:
            ShyColors(
                bg: Color(rgb: 0xFFFFFF),
                surface: Color(rgb: 0xFFFFFF),
                surface2: Color(rgb: 0xF0F0F0),
                surface3: Color(rgb: 0xE8E8E8),
                border: Color(rgb: 0x8A8A8A),
                text: Color(rgb: 0x000000),
                textMuted: Color(rgb: 0x3D3D3D),
                textFaint: Color(rgb: 0x454545),
                textDecorative: Color(rgb: 0x6B6B6B),
                danger: Color(rgb: 0xB33A4E),
                dangerText: Color(rgb: 0xB33A4E),
                success: Color(rgb: 0x2F9E6A),
                successText: Color(rgb: 0x247951),
                warning: Color(rgb: 0xC98A12),
                warningText: Color(rgb: 0x8F620D)
            )
        }
    }

    var dark: ShyColors {
        switch self {
        case .shy:
            ShyColors(
                bg: Color(rgb: 0x141412),
                surface: Color(rgb: 0x1B1B19),
                surface2: Color(rgb: 0x232320),
                surface3: Color(rgb: 0x2D2D29),
                border: Color(rgb: 0x2E2E2A),
                text: Color(rgb: 0xECEBE6),
                textMuted: Color(rgb: 0x9C9A92),
                textFaint: Color(rgb: 0x8D8B85),
                textDecorative: Color(rgb: 0x6C6A63),
                danger: Color(rgb: 0xC64B5F),
                dangerText: Color(rgb: 0xEF6B80),
                success: Color(rgb: 0x4CC48C),
                successText: Color(rgb: 0x4CC48C),
                warning: Color(rgb: 0xE3A83A),
                warningText: Color(rgb: 0xE3A83A)
            )
        case .paper:
            ShyColors(
                bg: Color(rgb: 0x1C1813),
                surface: Color(rgb: 0x231E18),
                surface2: Color(rgb: 0x2C261F),
                surface3: Color(rgb: 0x362F26),
                border: Color(rgb: 0x383026),
                text: Color(rgb: 0xEDE4D3),
                textMuted: Color(rgb: 0xA89A84),
                textFaint: Color(rgb: 0x9A8D79),
                textDecorative: Color(rgb: 0x7A6E5C),
                danger: Color(rgb: 0xC64B5F),
                dangerText: Color(rgb: 0xEF6B80),
                success: Color(rgb: 0x4CC48C),
                successText: Color(rgb: 0x4CC48C),
                warning: Color(rgb: 0xE3A83A),
                warningText: Color(rgb: 0xE3A83A)
            )
        case .fjord:
            ShyColors(
                bg: Color(rgb: 0x171C25),
                surface: Color(rgb: 0x1D232E),
                surface2: Color(rgb: 0x222833),
                surface3: Color(rgb: 0x2C3442),
                border: Color(rgb: 0x313A48),
                text: Color(rgb: 0xE6EBF2),
                textMuted: Color(rgb: 0xA3AEBD),
                textFaint: Color(rgb: 0x9CA7B6),
                textDecorative: Color(rgb: 0x79889C),
                danger: Color(rgb: 0xC64B5F),
                dangerText: Color(rgb: 0xEF879C),
                success: Color(rgb: 0x4CC48C),
                successText: Color(rgb: 0x4CC48C),
                warning: Color(rgb: 0xE3A83A),
                warningText: Color(rgb: 0xE3A83A)
            )
        case .moss:
            ShyColors(
                bg: Color(rgb: 0x161B16),
                surface: Color(rgb: 0x1D231D),
                surface2: Color(rgb: 0x252C25),
                surface3: Color(rgb: 0x2D362D),
                border: Color(rgb: 0x303830),
                text: Color(rgb: 0xE5EBE2),
                textMuted: Color(rgb: 0x9AA696),
                textFaint: Color(rgb: 0x8D9889),
                textDecorative: Color(rgb: 0x6E7A6A),
                danger: Color(rgb: 0xC64B5F),
                dangerText: Color(rgb: 0xEF6B80),
                success: Color(rgb: 0x4CC48C),
                successText: Color(rgb: 0x4CC48C),
                warning: Color(rgb: 0xE3A83A),
                warningText: Color(rgb: 0xE3A83A)
            )
        case .dusk:
            ShyColors(
                bg: Color(rgb: 0x1D1A24),
                surface: Color(rgb: 0x24202D),
                surface2: Color(rgb: 0x2C2836),
                surface3: Color(rgb: 0x343040),
                border: Color(rgb: 0x383242),
                text: Color(rgb: 0xECE7F2),
                textMuted: Color(rgb: 0xA79FB5),
                textFaint: Color(rgb: 0x9890A6),
                textDecorative: Color(rgb: 0x796F8A),
                danger: Color(rgb: 0xC64B5F),
                dangerText: Color(rgb: 0xEF6B80),
                success: Color(rgb: 0x4CC48C),
                successText: Color(rgb: 0x4CC48C),
                warning: Color(rgb: 0xE3A83A),
                warningText: Color(rgb: 0xE3A83A)
            )
        case .contrast:
            ShyColors(
                bg: Color(rgb: 0x0D0D0D),
                surface: Color(rgb: 0x141414),
                surface2: Color(rgb: 0x1F1F1F),
                surface3: Color(rgb: 0x282828),
                border: Color(rgb: 0x7A7A7A),
                text: Color(rgb: 0xFFFFFF),
                textMuted: Color(rgb: 0xD0D0D0),
                textFaint: Color(rgb: 0xC4C4C4),
                textDecorative: Color(rgb: 0xA5A5A5),
                danger: Color(rgb: 0xC64B5F),
                dangerText: Color(rgb: 0xEF6B80),
                success: Color(rgb: 0x4CC48C),
                successText: Color(rgb: 0x4CC48C),
                warning: Color(rgb: 0xE3A83A),
                warningText: Color(rgb: 0xE3A83A)
            )
        }
    }
}

nonisolated enum ShyAccent: String, CaseIterable, Sendable {
    case violet
    case blue
    case indigo
    case teal
    case pink
    case graphite

    var light: ShyAccentColors {
        switch self {
        case .violet:
            ShyAccentColors(
                accent: Color(rgb: 0x6B5CFF),
                accentStrong: Color(rgb: 0x5646F0),
                accentSoft: Color(rgb: 0xECEBFF),
                accentText: Color(rgb: 0x4B3DD6),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .blue:
            ShyAccentColors(
                accent: Color(rgb: 0x2A6FD6),
                accentStrong: Color(rgb: 0x215FBF),
                accentSoft: Color(rgb: 0xE5EEFC),
                accentText: Color(rgb: 0x1C5BB8),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .indigo:
            ShyAccentColors(
                accent: Color(rgb: 0x4A5BD4),
                accentStrong: Color(rgb: 0x3E4EC2),
                accentSoft: Color(rgb: 0xE8EAFB),
                accentText: Color(rgb: 0x3546B8),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .teal:
            ShyAccentColors(
                accent: Color(rgb: 0x0F7A72),
                accentStrong: Color(rgb: 0x0B6A63),
                accentSoft: Color(rgb: 0xDEF2EF),
                accentText: Color(rgb: 0x0A665F),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .pink:
            ShyAccentColors(
                accent: Color(rgb: 0xCC3D84),
                accentStrong: Color(rgb: 0xB83275),
                accentSoft: Color(rgb: 0xFCE8F2),
                accentText: Color(rgb: 0xAD2C6B),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .graphite:
            ShyAccentColors(
                accent: Color(rgb: 0x55534E),
                accentStrong: Color(rgb: 0x45433F),
                accentSoft: Color(rgb: 0xECEBE7),
                accentText: Color(rgb: 0x46443F),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        }
    }

    var dark: ShyAccentColors {
        switch self {
        case .violet:
            ShyAccentColors(
                accent: Color(rgb: 0x6F63E4),
                accentStrong: Color(rgb: 0x655ADA),
                accentSoft: Color(rgb: 0x26234A),
                accentText: Color(rgb: 0xB3ABFF),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .blue:
            ShyAccentColors(
                accent: Color(rgb: 0x3A74D6),
                accentStrong: Color(rgb: 0x3369C8),
                accentSoft: Color(rgb: 0x1A2A44),
                accentText: Color(rgb: 0x8AB8FF),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .indigo:
            ShyAccentColors(
                accent: Color(rgb: 0x5869D9),
                accentStrong: Color(rgb: 0x4E5FCC),
                accentSoft: Color(rgb: 0x1F2448),
                accentText: Color(rgb: 0xA8B3FF),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .teal:
            ShyAccentColors(
                accent: Color(rgb: 0x13827A),
                accentStrong: Color(rgb: 0x10746C),
                accentSoft: Color(rgb: 0x0F2A27),
                accentText: Color(rgb: 0x62D2C4),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .pink:
            ShyAccentColors(
                accent: Color(rgb: 0xC24283),
                accentStrong: Color(rgb: 0xB33A79),
                accentSoft: Color(rgb: 0x3A1A2C),
                accentText: Color(rgb: 0xF59AC6),
                onAccent: Color(rgb: 0xFFFFFF)
            )
        case .graphite:
            ShyAccentColors(
                accent: Color(rgb: 0xD4D2CA),
                accentStrong: Color(rgb: 0xC2C0B8),
                accentSoft: Color(rgb: 0x2C2C28),
                accentText: Color(rgb: 0xD8D6CF),
                onAccent: Color(rgb: 0x1B1B19)
            )
        }
    }
}

nonisolated enum ShyMotion {
    static let exitMillis = 80
    static let fastMillis = 100
    static let baseMillis = 150
    static let panelMillis = 200
    static let highlightMillis = 500

    /// The ease-out curve, over `millis`.
    static func easeOut(millis: Int) -> Animation {
        .timingCurve(0.23, 1, 0.32, 1, duration: Double(millis) / 1000)
    }
}

private extension Color {
    nonisolated init(rgb: UInt32) {
        self.init(
            .sRGB,
            red: Double((rgb >> 16) & 0xFF) / 255,
            green: Double((rgb >> 8) & 0xFF) / 255,
            blue: Double(rgb & 0xFF) / 255
        )
    }
}
