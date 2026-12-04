import SwiftUI

/// The message box under a channel or a thread, with the last refusal above it.
struct Composer: View {
    let placeholder: String
    @Bindable var box: MessageBox
    /// Why the messages above couldn't load or be marked read, shown when the box has nothing newer.
    let screenProblem: String?
    @Environment(\.shyColors) private var colors

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let problem = box.problem ?? screenProblem {
                Text(problem)
                    .font(.footnote)
                    .foregroundStyle(colors.dangerText)
            }
            if box.editingId != nil {
                HStack {
                    Text("Editing message").font(.footnote).foregroundStyle(colors.textMuted)
                    Spacer()
                    Button("Stop editing") { box.stopEditing() }.font(.footnote)
                }
            }
            HStack(alignment: .bottom) {
                TextField(placeholder, text: $box.draft, axis: .vertical)
                    .lineLimit(1...5)
                Button {
                    Task { await box.submit() }
                } label: {
                    Image(systemName: box.editingId == nil ? "arrow.up.circle.fill" : "checkmark.circle.fill").font(.title2)
                }
                .accessibilityLabel(box.editingId == nil ? "Send" : "Save")
                .disabled(box.isSending || box.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding()
        .background(.bar)
    }
}
