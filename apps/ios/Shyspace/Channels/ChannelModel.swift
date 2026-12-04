import Foundation
import Observation
import ShyCore

/// One channel's latest messages, kept current while a screen shows them, and its message box.
@Observable
final class ChannelModel {
    private(set) var messages: [ShownMessage] = []
    private(set) var isLoading = true
    /// Why the messages couldn't load or be marked read.
    private(set) var problem: String?
    private(set) var writeGate = WriteGate.open
    /// Who's in it, for a private channel you're in; nil otherwise.
    private(set) var channelMembers: ChannelMembers?
    let box: MessageBox
    @ObservationIgnored private let workspace: ShyWorkspace
    @ObservationIgnored private let channelId: String

    init(workspace: ShyWorkspace, channelId: String) {
        self.workspace = workspace
        self.channelId = channelId
        box = MessageBox(workspace: workspace, channelId: channelId)
    }

    /// Loads the latest messages, then reloads them on every change to this channel, until the
    /// calling task ends.
    func follow() async {
        let changes = workspace.changes()
        await reload()
        for await change in changes {
            switch change {
            case .messages(let channel) where channel == channelId:
                await reload()
            case .channels, .members, .sync:
                await reload()
            default:
                continue
            }
        }
    }

    /// You saw `message`, the newest: the channel is read up to it. A failure shows above the box.
    func markSeen(_ message: String) async {
        do {
            try await workspace.markRead(channel: channelId, message: message)
        } catch {
            problem = reason(of: error)
        }
    }

    private func reload() async {
        do {
            messages = try await workspace.shown(workspace.messages(channel: channelId, before: nil, limit: Self.pageSize))
            box.stopEditingUnlessAmong(messages)
            let channel = try await workspace.channels().first { $0.id == channelId }
            let people = try await workspace.members()
            writeGate = Shyspace.writeGate(channel, members: people)
            channelMembers = try await workspace.channelMembers(channel, people: people)
            problem = nil
        } catch {
            problem = reason(of: error)
        }
        isLoading = false
    }

    private static let pageSize: UInt32 = 50
}
