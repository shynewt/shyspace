import Foundation
import Observation
import ShyCore

/// What needs your attention in one workspace, kept current while the screen shows it.
@Observable
final class ActivityModel {
    /// Mentions of you and new replies in threads you follow, newest first.
    private(set) var attention: [InboxItem] = []
    /// Channels with unread messages; the core leaves out muted ones unless they mention you.
    private(set) var unreadChannels: [Channel] = []
    /// Each attention message's text as shown, by message id.
    private(set) var previews: [String: String] = [:]
    /// For channel titles: every channel, and the members that name direct messages.
    private(set) var channels: [Channel] = []
    private(set) var members: [Member] = []
    private(set) var isLoading = true
    private(set) var problem: String?
    @ObservationIgnored let workspace: ShyWorkspace

    init(workspace: ShyWorkspace) {
        self.workspace = workspace
    }

    var isCaughtUp: Bool {
        attention.isEmpty && unreadChannels.isEmpty
    }

    /// Loads what needs attention, then reloads it on every change that touches it, until the
    /// calling task ends.
    func follow() async {
        let changes = workspace.changes()
        await reload()
        for await change in changes {
            switch change {
            case .messages, .channels, .members, .sync:
                await reload()
            default:
                continue
            }
        }
    }

    /// Marks `channel` read up to its newest message; a failure shows above the list, which stays.
    func markRead(_ channel: String) async {
        do {
            try await workspace.markChannelRead(channel: channel)
        } catch {
            problem = reason(of: error)
        }
    }

    /// The name the item's channel shows with, as in the channel list.
    func channelTitle(of item: InboxItem) -> String {
        guard let channel = channels.first(where: { $0.id == item.message.channel }) else { return "#\(item.channelName)" }
        return Shyspace.channelTitle(channel, members: members)
    }

    private func reload() async {
        defer { isLoading = false }
        do {
            let inbox = try await workspace.inbox()
            let texts = try await workspace.plainTexts(texts: inbox.attention.map(\.message.text))
            channels = try await workspace.channels()
            members = try await workspace.members()
            attention = inbox.attention
            unreadChannels = inbox.channels
            previews = Dictionary(zip(inbox.attention.map(\.message.id), texts), uniquingKeysWith: { first, _ in first })
            problem = nil
        } catch {
            problem = reason(of: error)
        }
    }
}

/// What happened, in one line: "Ada mentioned you in #general".
func attentionLine(_ item: InboxItem, channelTitle: String) -> String {
    let name = displayName(item.message.authorName, id: item.message.author)
    switch item.reason {
    case .mention:
        return "\(name) mentioned you in \(channelTitle)"
    case .threadReply:
        return "\(name) replied in a thread in \(channelTitle)"
    }
}

/// Where an item opens: its thread when it's in one, mentions in a thread too.
func route(to item: InboxItem, workspaceId: String, channelTitle: String) -> Route {
    guard let root = item.threadRoot else {
        return .channel(workspaceId: workspaceId, channelId: item.message.channel, title: channelTitle)
    }
    return .thread(workspaceId: workspaceId, channelId: item.message.channel, rootId: root, channelTitle: channelTitle)
}
