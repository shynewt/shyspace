import SwiftUI

/// The first screen on an iPhone with no workspace: link it to an account on a computer.
struct WelcomeView: View {
    /// Why the last link stopped, in the core's words.
    let problem: String?
    let onLink: () -> Void
    @Environment(\.shyColors) private var colors

    var body: some View {
        VStack(spacing: 16) {
            Spacer()
            Text("shyspace").font(.largeTitle.bold())
            Text("A team workspace for chat, pages and AI agents.")
                .multilineTextAlignment(.center)
                .foregroundStyle(colors.textMuted)
            Spacer()
            if let problem {
                Text(problem)
                    .multilineTextAlignment(.center)
                    .foregroundStyle(colors.dangerText)
            }
            Button(action: onLink) {
                Text("I already use shyspace").frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            Text("Link this iPhone to your account on your computer.")
                .font(.footnote)
                .foregroundStyle(colors.textMuted)
        }
        .padding()
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(colors.bg)
    }
}
