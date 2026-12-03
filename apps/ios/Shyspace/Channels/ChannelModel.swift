import Foundation
import Observation
import ShyCore

/// One channel's latest messages, kept current while a screen shows them, and its message box.
@Observable
final class ChannelModel {
    /// A message as the screen shows it: its body as plain text.
    struct ShownMessage: Identifiable, Equatable {
        let id: String
        let authorName: String
        let text: String
        let createdMs: Int64
    }

    private(set) var messages: [ShownMessage] = []
    private(set) var isLoading = true
    private(set) var problem: String?
    var draft = ""
    @ObservationIgnored private let workspace: ShyWorkspace
    @ObservationIgnored private let channelId: String

    init(workspace: ShyWorkspace, channelId: String) {
        self.workspace = workspace
        self.channelId = channelId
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
            case .sync:
                await reload()
            default:
                continue
            }
        }
    }

    /// Sends what's in the message box. The box empties at once and gets the text back, in
    /// front of anything typed meanwhile, if the core refuses it.
    func send() async {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        draft = ""
        do {
            _ = try await workspace.sendMessage(channel: channelId, text: text, replyTo: nil)
            problem = nil
        } catch {
            draft = Self.draft(afterFailing: text, typedMeanwhile: draft)
            problem = reason(of: error)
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
            let latest = try await workspace.messages(channel: channelId, before: nil, limit: Self.pageSize)
            let texts = try await workspace.plainTexts(texts: latest.map(\.text))
            messages = zip(latest, texts).map { message, text in
                ShownMessage(id: message.id, authorName: message.authorName, text: text, createdMs: message.createdMs)
            }
            problem = nil
        } catch {
            problem = reason(of: error)
        }
        isLoading = false
    }

    /// The box after `failed` didn't go: it comes back, in front of anything typed meanwhile.
    static func draft(afterFailing failed: String, typedMeanwhile: String) -> String {
        typedMeanwhile.isEmpty ? failed : "\(failed)\n\(typedMeanwhile)"
    }

    private static let pageSize: UInt32 = 50
}
