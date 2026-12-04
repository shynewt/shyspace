import Foundation
import ShyCore
import Testing
@testable import Shyspace

struct ActivityLineTests {
    @Test func eachItemSaysWhoDidWhatWhere() {
        #expect(attentionLine(.test(reason: .mention), channelTitle: "#general") == "Bo mentioned you in #general")
        #expect(attentionLine(.test(reason: .threadReply), channelTitle: "#general") == "Bo replied in a thread in #general")
        #expect(attentionLine(.test(reason: .mention, authorName: " "), channelTitle: "Notes") == "member bo1234 mentioned you in Notes")
    }

    @Test func anItemInAThreadOpensTheThreadAndOtherwiseTheChannel() {
        #expect(route(to: .test(reason: .mention), workspaceId: "acme", channelTitle: "#general")
            == .channel(workspaceId: "acme", channelId: "general-id", title: "#general"))
        #expect(route(to: .test(reason: .threadReply, threadRoot: "root"), workspaceId: "acme", channelTitle: "#general")
            == .thread(workspaceId: "acme", channelId: "general-id", rootId: "root", channelTitle: "#general"))
    }
}

struct ActivityModelTests {
    @Test func aNewWorkspaceIsAllCaughtUpAndMarkingReadRaisesNothing() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let general = try #require(try await acme.channels().first { $0.name == "general" })
        _ = try await acme.sendMessage(channel: general.id, text: "lunch at noon?", replyTo: nil)
        let model = ActivityModel(workspace: acme)
        let following = Task { await model.follow() }
        try await eventually("activity to load") { !model.isLoading }

        // Your own messages never need your attention.
        #expect(model.isCaughtUp)
        await model.markRead(general.id)
        #expect(model.problem == nil)
        following.cancel()
        try await core.close()
    }
}

extension InboxItem {
    static func test(reason: InboxReason, authorName: String = "Bo", threadRoot: String? = nil) -> InboxItem {
        InboxItem(message: .test(authorName: authorName), channelName: "general", threadRoot: threadRoot, reason: reason)
    }
}

extension Message {
    static func test(authorName: String) -> Message {
        Message(
            id: "message-id", channel: "general-id", author: "bo1234567", device: "bo1234567", authorName: authorName,
            authorIsBot: false, text: "lunch?", replyTo: nil, createdMs: 1_764_763_200_000, lamport: 1, isEdited: false,
            canEdit: false, canDelete: false, mentionsMe: true, saved: nil, replyCount: 0, lastReplyMs: nil,
            recentReplyAuthors: [], lastReplyAuthor: nil, lastReplyPreview: nil, isFollowing: false, unreadReplies: 0,
            reactions: [], files: []
        )
    }
}
