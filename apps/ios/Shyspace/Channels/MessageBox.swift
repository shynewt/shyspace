import Foundation
import Observation
import ShyCore

/// The box under a channel or a thread: what's typed, the message being edited instead, and the
/// core's last refusal; and what can be done to a message from there.
@Observable
final class MessageBox {
    var draft = ""
    /// The message the box edits instead of sending a new one.
    private(set) var editingId: String?
    private(set) var problem: String?
    @ObservationIgnored private let workspace: ShyWorkspace
    @ObservationIgnored private let channelId: String
    /// The thread new messages go into; nil for the channel itself.
    @ObservationIgnored private let replyTo: String?

    init(workspace: ShyWorkspace, channelId: String, replyTo: String? = nil) {
        self.workspace = workspace
        self.channelId = channelId
        self.replyTo = replyTo
    }

    /// Sends what's typed, or saves it over the message being edited. A new message leaves the
    /// box at once and comes back, in front of anything typed meanwhile, if the core refuses
    /// it; an edit stays in the box until it's saved.
    func submit() async {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        if let editingId {
            await save(text, over: editingId)
        } else {
            await send(text)
        }
    }

    /// Puts `message`'s text in the box to change it.
    func startEditing(_ message: ShownMessage) {
        editingId = message.id
        draft = message.markdown
        problem = nil
    }

    func stopEditing() {
        editingId = nil
        draft = ""
    }

    /// Stops editing a message that's no longer among `messages`: deleted, here or elsewhere.
    func stopEditingUnlessAmong(_ messages: [ShownMessage]) {
        guard let editingId, !messages.contains(where: { $0.id == editingId }) else { return }
        stopEditing()
    }

    func react(to message: String, with emoji: String, isAdding: Bool) async {
        await attempt { try await self.workspace.react(message: message, emoji: emoji, active: isAdding) }
    }

    func delete(_ message: String) async {
        await attempt { try await self.workspace.deleteMessage(message: message) }
    }

    /// The box after `failed` didn't go: it comes back, in front of anything typed meanwhile.
    static func draft(afterFailing failed: String, typedMeanwhile: String) -> String {
        typedMeanwhile.isEmpty ? failed : "\(failed)\n\(typedMeanwhile)"
    }

    private func send(_ text: String) async {
        draft = ""
        do {
            _ = try await workspace.sendMessage(channel: channelId, text: text, replyTo: replyTo)
            problem = nil
        } catch {
            draft = Self.draft(afterFailing: text, typedMeanwhile: draft)
            problem = reason(of: error)
        }
    }

    private func save(_ text: String, over message: String) async {
        do {
            try await workspace.editMessage(message: message, text: text)
            stopEditing()
            problem = nil
        } catch {
            problem = reason(of: error)
        }
    }

    private func attempt(_ action: () async throws -> Void) async {
        do {
            try await action()
            problem = nil
        } catch {
            problem = reason(of: error)
        }
    }
}
