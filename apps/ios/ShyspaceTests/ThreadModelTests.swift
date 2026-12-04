import Foundation
import ShyCore
import Testing
@testable import Shyspace

struct ThreadModelTests {
    @Test func aReplyShowsUnderItsMessageAndTheChannelCountsIt() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let general = try #require(try await acme.channels().first { $0.name == "general" })
        let root = try await acme.sendMessage(channel: general.id, text: "lunch at noon?", replyTo: nil)
        let thread = ThreadModel(workspace: acme, channelId: general.id, rootId: root)
        let channel = ChannelModel(workspace: acme, channelId: general.id)
        let followingThread = Task { await thread.follow() }
        let followingChannel = Task { await channel.follow() }
        try await eventually("the thread to load") { thread.root != nil }

        thread.box.draft = "  sure  "
        await thread.box.submit()

        #expect(thread.box.draft == "")
        try await eventually("the reply to show") { thread.replies.map(\.text) == ["sure"] }
        #expect(thread.root?.text == "lunch at noon?")
        try await eventually("the channel to count it") { channel.messages.first?.replyCount == 1 }
        #expect(channel.messages.map(\.text) == ["lunch at noon?"])
        await thread.markSeen(try #require(thread.replies.last?.id))
        #expect(thread.problem == nil)
        followingThread.cancel()
        followingChannel.cancel()
        try await core.close()
    }

    @Test func aThreadWhoseFirstMessageWasDeletedSaysSo() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let general = try #require(try await acme.channels().first { $0.name == "general" })
        let root = try await acme.sendMessage(channel: general.id, text: "lunch at noon?", replyTo: nil)
        _ = try await acme.sendMessage(channel: general.id, text: "sure", replyTo: root)
        let thread = ThreadModel(workspace: acme, channelId: general.id, rootId: root)
        let following = Task { await thread.follow() }
        try await eventually("the thread to load") { thread.root != nil }

        try await acme.deleteMessage(message: root)

        try await eventually("the thread to be gone") { thread.isGone }
        #expect(thread.problem == nil)
        following.cancel()
        try await core.close()
    }
}
