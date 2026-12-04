import ShyCore

/// A message as the screens show it: its body as plain text.
struct ShownMessage: Identifiable, Equatable {
    let id: String
    let authorName: String
    let text: String
    let createdMs: Int64
    let replyCount: Int
}

extension ShyWorkspace {
    /// `messages` as the screens show them, their bodies as plain text.
    func shown(_ messages: [Message]) async throws -> [ShownMessage] {
        let texts = try await plainTexts(texts: messages.map(\.text))
        return zip(messages, texts).map { message, text in
            ShownMessage(id: message.id, authorName: message.authorName, text: text, createdMs: message.createdMs, replyCount: Int(message.replyCount))
        }
    }
}
