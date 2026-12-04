import Foundation
import Observation
import ShyCore

/// The channels, notes and direct messages you're in, kept current while a screen shows them.
@Observable
final class ChannelsModel {
    private(set) var list = ChannelList()
    /// For the names of direct messages.
    private(set) var members: [Member] = []
    /// Whether this iPhone has its private channels and direct messages yet.
    private(set) var privateAccess = PrivateAccess.ready
    private(set) var isLoading = true
    private(set) var problem: String?
    @ObservationIgnored let workspace: ShyWorkspace

    init(workspace: ShyWorkspace) {
        self.workspace = workspace
    }

    /// Loads the channels, then reloads them on every change that touches them, until the
    /// calling task ends.
    func follow() async {
        // Listening starts before the first load, so no change falls between the two.
        let changes = workspace.changes()
        await reload()
        for await change in changes {
            switch change {
            case .channels, .messages, .members, .sync:
                await reload()
            default:
                continue
            }
        }
    }

    private func reload() async {
        do {
            list = ChannelList(from: try await workspace.channels())
            members = try await workspace.members()
            privateAccess = try await workspace.privateAccess()
            problem = nil
        } catch {
            problem = reason(of: error)
        }
        isLoading = false
    }
}

/// What Home says while this iPhone waits for its private channels and direct messages; nil once
/// it has them. The words match Android's, "phone" included.
func privateAccessLine(_ access: PrivateAccess) -> String? {
    switch access {
    case .notAdded:
        return "Private channels and DMs arrive once your workspace adds this phone."
    case .awaitingSecrets:
        return "Private channels and DMs arrive shortly."
    case .removed:
        return "This phone was removed from the workspace."
    case .ready:
        return nil
    }
}
