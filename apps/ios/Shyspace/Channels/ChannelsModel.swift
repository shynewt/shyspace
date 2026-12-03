import Foundation
import Observation
import ShyCore

/// The channels you're in, kept current while a screen shows them.
@Observable
final class ChannelsModel {
    private(set) var channels: [Channel] = []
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
            case .channels, .messages, .sync:
                await reload()
            default:
                continue
            }
        }
    }

    private func reload() async {
        do {
            channels = try await workspace.channels().filter { $0.isMember && ($0.kind == .public || $0.kind == .private) }
            problem = nil
        } catch {
            problem = reason(of: error)
        }
        isLoading = false
    }
}
