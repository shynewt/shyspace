import ShyCore

/// A message as the screens show it: its body as plain text.
struct ShownMessage: Identifiable, Equatable {
    let id: String
    let authorName: String
    let text: String
    /// The text as written, for editing it.
    let markdown: String
    let createdMs: Int64
    let isEdited: Bool
    let canEdit: Bool
    let canDelete: Bool
    let reactions: [Reaction]
    let replyCount: Int
}

extension ShyWorkspace {
    /// `messages` as the screens show them, their bodies as plain text.
    func shown(_ messages: [Message]) async throws -> [ShownMessage] {
        let texts = try await plainTexts(texts: messages.map(\.text))
        return zip(messages, texts).map { message, text in
            ShownMessage(
                id: message.id, authorName: message.authorName, text: text, markdown: message.text,
                createdMs: message.createdMs, isEdited: message.isEdited, canEdit: message.canEdit,
                canDelete: message.canDelete, reactions: message.reactions, replyCount: Int(message.replyCount)
            )
        }
    }
}
