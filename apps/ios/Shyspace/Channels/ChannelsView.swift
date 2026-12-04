import ShyCore
import SwiftUI

/// A workspace's channels, notes and direct messages you're in, like the desktop's sidebar.
struct ChannelsView: View {
    @State private var model: ChannelsModel
    @Environment(\.shyColors) private var colors

    init(workspace: ShyWorkspace) {
        _model = State(initialValue: ChannelsModel(workspace: workspace))
    }

    var body: some View {
        List {
            Section("Channels") {
                rows(model.list.channels)
            }
            if !model.list.direct.isEmpty {
                Section("Direct messages") {
                    rows(model.list.direct)
                }
            }
        }
        .scrollContentBackground(.hidden)
        .background(colors.bg)
        .overlay {
            if model.isLoading {
                ProgressView()
            } else if let problem = model.problem, model.list.channels.isEmpty {
                ContentUnavailableView("Channels couldn't load", systemImage: "exclamationmark.triangle", description: Text(problem))
            }
        }
        .navigationTitle(model.workspace.name())
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                NavigationLink(value: Route.activity(workspaceId: model.workspace.workspaceId())) {
                    Label("Activity", systemImage: "bell")
                }
            }
            ToolbarItem(placement: .topBarTrailing) {
                NavigationLink(value: Route.devices(workspaceId: model.workspace.workspaceId())) {
                    Label("Your devices", systemImage: "laptopcomputer.and.iphone")
                }
            }
        }
        .task { await model.follow() }
    }

    private func rows(_ channels: [Channel]) -> some View {
        ForEach(channels, id: \.id) { channel in
            let title = channelTitle(channel, members: model.members)
            NavigationLink(value: Route.channel(workspaceId: model.workspace.workspaceId(), channelId: channel.id, title: title)) {
                ChannelRow(channel: channel, title: title)
            }
        }
    }
}

private struct ChannelRow: View {
    let channel: Channel
    let title: String
    @Environment(\.shyColors) private var colors

    var body: some View {
        Label(name, systemImage: icon)
            .fontWeight(channel.unread > 0 && !isMuted ? .semibold : .regular)
            .foregroundStyle(isMuted ? colors.textFaint : colors.text)
            .badge(Int(channel.unreadMentions))
            .accessibilityLabel(accessibleName)
    }

    private var isMuted: Bool { channel.notify == .nothing }

    /// Channels show their name beside their icon; notes and direct messages, their title.
    private var name: String {
        channel.kind == .public || channel.kind == .private ? channel.name : title
    }

    private var icon: String {
        switch channel.kind {
        case .public: "number"
        case .private: "lock"
        case .notes: "note.text"
        case .dm: "person"
        }
    }

    private var accessibleName: String {
        let state = [channel.kind == .private ? "private" : nil, isMuted ? "muted" : channel.unread > 0 ? "unread" : nil].compactMap { $0 }
        return ([name] + state).joined(separator: ", ")
    }
}
