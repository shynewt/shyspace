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
    private(set) var problem: String?
    var draft = ""
    @ObservationIgnored private let workspace: ShyWorkspace
    @ObservationIgnored private let channelId: String
    @ObservationIgnored private let rootId: String

    init(workspace: ShyWorkspace, channelId: String, rootId: String) {
        self.workspace = workspace
        self.channelId = channelId
        self.rootId = rootId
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
            case .sync:
                await reload()
            default:
                continue
            }
        }
    }

    /// Sends what's in the reply box. It empties at once and gets the text back, in front of
    /// anything typed meanwhile, if the core refuses it.
    func reply() async {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        draft = ""
        do {
            _ = try await workspace.sendMessage(channel: channelId, text: text, replyTo: rootId)
            problem = nil
        } catch {
            draft = ChannelModel.draft(afterFailing: text, typedMeanwhile: draft)
            problem = reason(of: error)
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
