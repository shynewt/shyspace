import SwiftUI

/// One message: its author, time and text, and in a channel, the way into its thread.
struct MessageRow: View {
    let message: ShownMessage
    /// Where its thread opens; nil inside the thread itself.
    var thread: Route?
    @Environment(\.shyColors) private var colors

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline) {
                    Text(message.authorName).font(.subheadline.weight(.semibold))
                    Text(Date(timeIntervalSince1970: Double(message.createdMs) / 1000), format: .dateTime.hour().minute())
                        .font(.caption)
                        .foregroundStyle(colors.textFaint)
                }
                Text(message.text)
                    .foregroundStyle(colors.text)
                    .textSelection(.enabled)
            }
            .accessibilityElement(children: .combine)
            if let thread, message.replyCount > 0 {
                NavigationLink(value: thread) {
                    Text(message.replyCount == 1 ? "1 reply" : "\(message.replyCount) replies")
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(.tint)
                }
                .buttonStyle(.plain)
            }
        }
        .contextMenu {
            if let thread {
                NavigationLink(value: thread) {
                    Label("Reply in thread", systemImage: "arrowshape.turn.up.left")
                }
            }
        }
    }
}
