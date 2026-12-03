import Foundation
import Observation
import ShyCore

/// The channels, notes and direct messages you're in, kept current while a screen shows them.
@Observable
final class ChannelsModel {
    private(set) var list = ChannelList()
    /// For the names of direct messages.
    private(set) var members: [Member] = []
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
            problem = nil
        } catch {
            problem = reason(of: error)
        }
        isLoading = false
    }
}
