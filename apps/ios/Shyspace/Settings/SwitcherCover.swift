import SwiftUI

extension View {
    /// Covers the app whenever it isn't in front while `hides`, so the app switcher's snapshot
    /// shows nothing of it. iOS gives no way to block screenshots or screen recording.
    func switcherCover(hides: Bool) -> some View {
        modifier(SwitcherCover(hides: hides))
    }
}

/// The app is covered when the person chose to hide its content and it isn't in front: the
/// switcher takes its snapshot as the app goes inactive.
func isCovered(hides: Bool, phase: ScenePhase) -> Bool {
    hides && phase != .active
}

private struct SwitcherCover: ViewModifier {
    let hides: Bool
    @Environment(\.scenePhase) private var phase
    @Environment(\.shyColors) private var colors

    func body(content: Content) -> some View {
        content.overlay {
            // Shown at once: a fade could still be under way when the snapshot is taken.
            if isCovered(hides: hides, phase: phase) {
                colors.bg
                    .ignoresSafeArea()
                    .overlay { Text("shyspace").font(.title2.weight(.semibold)).foregroundStyle(colors.textMuted) }
                    .accessibilityHidden(true)
            }
        }
    }
}
