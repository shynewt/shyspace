import ShyCore
import SwiftUI

/// Mentions of you, new replies in threads you follow, and channels with unread messages.
struct ActivityView: View {
    @State private var model: ActivityModel
    @Environment(\.shyColors) private var colors

    init(workspace: ShyWorkspace) {
        _model = State(initialValue: ActivityModel(workspace: workspace))
    }

    var body: some View {
        List {
            if let problem = model.problem {
                Text(problem).foregroundStyle(colors.dangerText)
            }
            if !model.attention.isEmpty {
                Section("Mentions and replies") {
                    ForEach(model.attention, id: \.message.id) { item in
                        let title = model.channelTitle(of: item)
                        NavigationLink(value: route(to: item, workspaceId: model.workspace.workspaceId(), channelTitle: title)) {
                            AttentionRow(item: item, channelTitle: title, preview: model.previews[item.message.id] ?? item.message.text)
                        }
                    }
                }
            }
            if !model.unreadChannels.isEmpty {
                Section("Unread channels") {
                    ForEach(model.unreadChannels, id: \.id) { channel in
                        unreadRow(channel)
                    }
                }
            }
        }
        .scrollContentBackground(.hidden)
        .background(colors.bg)
        .overlay {
            if model.isLoading {
                ProgressView()
            } else if model.isCaughtUp && model.problem == nil {
                ContentUnavailableView(
                    "You're all caught up",
                    systemImage: "checkmark.circle",
                    description: Text("Mentions of you and new replies in threads you follow show up here.")
                )
            }
        }
        .navigationTitle("Activity")
        .navigationBarTitleDisplayMode(.inline)
        .task { await model.follow() }
    }

    private func unreadRow(_ channel: Channel) -> some View {
        let title = channelTitle(channel, members: model.members)
        return HStack {
            NavigationLink(value: Route.channel(workspaceId: model.workspace.workspaceId(), channelId: channel.id, title: title)) {
                HStack {
                    Text(title).fontWeight(.semibold)
                    Spacer()
                    if channel.unreadMentions > 0 {
                        Text("@\(channel.unreadMentions)")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(colors.dangerText)
                            .accessibilityLabel(channel.unreadMentions == 1 ? "1 unread mention" : "\(channel.unreadMentions) unread mentions")
                    }
                    Text("\(channel.unread)")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.tint)
                        .accessibilityLabel(channel.unread == 1 ? "1 unread message" : "\(channel.unread) unread messages")
                }
            }
            Button("Mark read") {
                Task { await model.markRead(channel.id) }
            }
            .buttonStyle(.borderless)
            .accessibilityLabel("Mark \(title) read")
        }
    }
}

private struct AttentionRow: View {
    let item: InboxItem
    let channelTitle: String
    let preview: String
    @Environment(\.shyColors) private var colors

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: .firstTextBaseline) {
                Text(attentionLine(item, channelTitle: channelTitle))
                    .font(.subheadline)
                    .foregroundStyle(colors.textMuted)
                    .lineLimit(2)
                Spacer()
                Text(Date(timeIntervalSince1970: Double(item.message.createdMs) / 1000), format: .relative(presentation: .named))
                    .font(.caption)
                    .foregroundStyle(colors.textFaint)
            }
            Text(preview)
                .foregroundStyle(colors.text)
                .lineLimit(2)
        }
        .accessibilityElement(children: .combine)
    }
}
