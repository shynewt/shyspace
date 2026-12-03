import SwiftUI

extension EnvironmentValues {
    /// The colours of the palette on show, for the system's light or dark side.
    @Entry var shyColors: ShyColors = ShyPalette.shy.light
}

extension View {
    /// The desktop's default palette and accent, following the system's light or dark side.
    func shyTheme() -> some View {
        modifier(ShyThemed())
    }
}

private struct ShyThemed: ViewModifier {
    @Environment(\.colorScheme) private var colorScheme

    func body(content: Content) -> some View {
        let isDark = colorScheme == .dark
        content
            .environment(\.shyColors, isDark ? ShyPalette.shy.dark : ShyPalette.shy.light)
            .tint(isDark ? ShyAccent.violet.dark.accent : ShyAccent.violet.light.accent)
    }
}
