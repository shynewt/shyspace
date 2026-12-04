import ShyCore
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// The desktop's quick reactions, in its order.
let quickReactions = ["👍", "❤️", "😂", "🎉", "👀", "🚀"]

/// One message: its author, time, text and reactions, and what can be done with it.
struct MessageRow: View {
    let message: ShownMessage
    let box: MessageBox
    /// Where its thread opens; nil inside the thread itself.
    var thread: Route?
    @State private var isConfirmingDelete = false
    @Environment(\.shyColors) private var colors

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline) {
                    Text(message.authorName).font(.subheadline.weight(.semibold))
                    Text(Date(timeIntervalSince1970: Double(message.createdMs) / 1000), format: .dateTime.hour().minute())
                        .font(.caption)
                        .foregroundStyle(colors.textFaint)
                    if message.isEdited {
                        Text("(edited)").font(.caption).foregroundStyle(colors.textFaint)
                    }
                }
                Text(message.text)
                    .foregroundStyle(colors.text)
                    .textSelection(.enabled)
            }
            .accessibilityElement(children: .combine)
            if !message.reactions.isEmpty {
                ReactionChips(reactions: message.reactions) { reaction in
                    Task { await box.react(to: message.id, with: reaction.emoji, isAdding: !reaction.mine) }
                }
            }
            if let thread, message.replyCount > 0 {
                NavigationLink(value: thread) {
                    Text(message.replyCount == 1 ? "1 reply" : "\(message.replyCount) replies")
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(.tint)
                }
                .buttonStyle(.plain)
            }
        }
        .contextMenu { actions }
        .confirmationDialog("Delete this message?", isPresented: $isConfirmingDelete, titleVisibility: .visible) {
            Button("Delete message", role: .destructive) {
                Task { await box.delete(message.id) }
            }
        } message: {
            Text("It disappears for everyone, along with its reactions. This can't be undone.")
        }
    }

    @ViewBuilder private var actions: some View {
        ControlGroup {
            ForEach(quickReactions, id: \.self) { emoji in
                let isMine = message.reactions.contains { $0.emoji == emoji && $0.mine }
                Button(emoji) {
                    Task { await box.react(to: message.id, with: emoji, isAdding: !isMine) }
                }
                .accessibilityLabel(isMine ? "Remove your \(emoji)" : "React with \(emoji)")
            }
        }
        .controlGroupStyle(.compactMenu)
        if let thread {
            NavigationLink(value: thread) {
                Label("Reply in thread", systemImage: "arrowshape.turn.up.left")
            }
        }
        Button("Copy text", systemImage: "doc.on.doc") {
            // Kept to this iPhone: not handed to the person's other Apple devices.
            UIPasteboard.general.setItems([[UTType.plainText.identifier: message.text]], options: [.localOnly: true])
        }
        if message.canEdit {
            Button("Edit", systemImage: "pencil") { box.startEditing(message) }
        }
        if message.canDelete {
            Button("Delete", systemImage: "trash", role: .destructive) { isConfirmingDelete = true }
        }
    }
}

/// A message's reactions; tapping one adds yours or takes it back.
private struct ReactionChips: View {
    let reactions: [Reaction]
    let onToggle: (Reaction) -> Void
    @Environment(\.shyColors) private var colors

    var body: some View {
        HStack(spacing: 6) {
            ForEach(reactions, id: \.emoji) { reaction in
                Button {
                    onToggle(reaction)
                } label: {
                    Text("\(reaction.emoji) \(reaction.count)")
                        .font(.subheadline)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(reaction.mine ? AnyShapeStyle(TintShapeStyle.tint.opacity(0.15)) : AnyShapeStyle(colors.surface2), in: Capsule())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(reaction.mine ? "Remove your \(reaction.emoji), \(reaction.count)" : "React with \(reaction.emoji), \(reaction.count)")
                .accessibilityAddTraits(reaction.mine ? .isSelected : [])
            }
        }
    }
}
