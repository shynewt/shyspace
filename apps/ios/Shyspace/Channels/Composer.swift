import SwiftUI

/// The message box under a channel or a thread, with the core's last refusal above it.
struct Composer: View {
    let placeholder: String
    @Binding var draft: String
    let problem: String?
    let onSend: () -> Void
    @Environment(\.shyColors) private var colors

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let problem {
                Text(problem)
                    .font(.footnote)
                    .foregroundStyle(colors.dangerText)
            }
            HStack(alignment: .bottom) {
                TextField(placeholder, text: $draft, axis: .vertical)
                    .lineLimit(1...5)
                Button(action: onSend) {
                    Image(systemName: "arrow.up.circle.fill").font(.title2)
                }
                .accessibilityLabel("Send")
                .disabled(draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding()
        .background(.bar)
    }
}
