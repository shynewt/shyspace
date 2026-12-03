import ShyCore
import SwiftUI

/// A workspace's channels you're in, like the desktop's sidebar.
struct ChannelsView: View {
    @State private var model: ChannelsModel
    @Environment(\.shyColors) private var colors

    init(workspace: ShyWorkspace) {
        _model = State(initialValue: ChannelsModel(workspace: workspace))
    }

    var body: some View {
        List(model.channels, id: \.id) { channel in
            NavigationLink(value: Route.channel(workspaceId: model.workspace.workspaceId(), channelId: channel.id, name: channel.name)) {
                ChannelRow(channel: channel)
            }
        }
        .scrollContentBackground(.hidden)
        .background(colors.bg)
        .overlay {
            if model.isLoading {
                ProgressView()
            } else if let problem = model.problem, model.channels.isEmpty {
                ContentUnavailableView("Channels couldn't load", systemImage: "exclamationmark.triangle", description: Text(problem))
            }
        }
        .navigationTitle(model.workspace.name())
        .task { await model.follow() }
    }
}

private struct ChannelRow: View {
    let channel: Channel

    var body: some View {
        Label(channel.name, systemImage: channel.kind == .private ? "lock" : "number")
            .fontWeight(channel.unread > 0 ? .semibold : .regular)
            .badge(Int(channel.unreadMentions))
            .accessibilityLabel(channel.kind == .private ? "\(channel.name), private" : channel.name)
    }
}
