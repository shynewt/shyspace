import Foundation
import Observation
import ShyCore

/// One thread, its first message and replies, kept current while a screen shows it, and its
/// reply box.
@Observable
final class ThreadModel {
    private(set) var root: ShownMessage?
    /// Oldest first, under the root.
    private(set) var replies: [ShownMessage] = []
    private(set) var isLoading = true
    /// The first message was deleted, and the thread with it.
    private(set) var isGone = false
    /// Why the thread couldn't load or be marked read.
    private(set) var problem: String?
    private(set) var writeGate = WriteGate.open
    let box: MessageBox
    @ObservationIgnored private let workspace: ShyWorkspace
    @ObservationIgnored private let channelId: String
    @ObservationIgnored private let rootId: String

    init(workspace: ShyWorkspace, channelId: String, rootId: String) {
        self.workspace = workspace
        self.channelId = channelId
        self.rootId = rootId
        box = MessageBox(workspace: workspace, channelId: channelId, replyTo: rootId)
    }

    /// Loads the thread, then reloads it on every change to its channel, until the calling
    /// task ends.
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

    /// You saw `message`, the newest reply: the thread is read up to it.
    func markSeen(_ message: String) async {
        do {
            try await workspace.markThreadRead(root: rootId, message: message)
        } catch {
            problem = reason(of: error)
        }
    }

    private func reload() async {
        defer { isLoading = false }
        do {
            let thread = try await workspace.shown(workspace.thread(root: rootId))
            root = thread.first
            replies = Array(thread.dropFirst())
            box.stopEditingUnlessAmong(thread)
            writeGate = try await workspace.writeGate(of: channelId)
            problem = nil
        } catch let threadFailure {
            await explain(threadFailure)
        }
    }

    /// A thread that won't load is gone if its first message is; otherwise the core says why.
    private func explain(_ threadFailure: any Error) async {
        do {
            isGone = try await workspace.linkedMessage(id: rootId) == nil
            if !isGone { problem = reason(of: threadFailure) }
        } catch {
            problem = reason(of: error)
        }
    }
}
