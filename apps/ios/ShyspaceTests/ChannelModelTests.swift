import Foundation
import ShyCore
import Testing
@testable import Shyspace

struct ChannelModelTests {
    @Test func aSentMessageShowsAsPlainTextAndTheBoxEmpties() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let general = try #require(try await acme.channels().first { $0.name == "general" })
        let model = ChannelModel(workspace: acme, channelId: general.id)
        let following = Task { await model.follow() }
        try await eventually("the messages to load") { !model.isLoading }

        model.box.draft = "  **lunch** at noon?  "
        await model.box.submit()

        #expect(model.box.draft == "")
        try await eventually("the message to show") { !model.messages.isEmpty }
        #expect(model.messages.map(\.text) == ["lunch at noon?"])
        #expect(model.messages.first?.authorName == "Ada")
        #expect(model.writeGate == .open)
        // Only private channels have a members sheet.
        #expect(model.channelMembers == nil)
        following.cancel()
        try await core.close()
    }

    @Test func aMessageSentElsewhereShowsWithoutReopening() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let general = try #require(try await acme.channels().first { $0.name == "general" })
        let model = ChannelModel(workspace: acme, channelId: general.id)
        let following = Task { await model.follow() }
        try await eventually("the messages to load") { !model.isLoading }

        _ = try await acme.sendMessage(channel: general.id, text: "from the desktop", replyTo: nil)

        try await eventually("the new message to show") { model.messages.map(\.text) == ["from the desktop"] }
        following.cancel()
        try await core.close()
    }

    @Test func aBlankBoxSendsNothing() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let general = try #require(try await acme.channels().first { $0.name == "general" })
        let model = ChannelModel(workspace: acme, channelId: general.id)

        model.box.draft = "  \n "
        await model.box.submit()

        #expect(try await acme.messages(channel: general.id, before: nil, limit: 10).isEmpty)
        try await core.close()
    }

    @Test func aRefusedMessageGoesBackToTheBoxWithTheReason() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let general = try #require(try await acme.channels().first { $0.name == "general" })
        let model = ChannelModel(workspace: acme, channelId: general.id)
        let tooLong = String(repeating: "a", count: 40_001)

        model.box.draft = tooLong
        await model.box.submit()

        #expect(model.box.draft == tooLong)
        #expect(model.box.problem != nil)
        try await core.close()
    }

    @Test func textThatDidntGoComesBackInFrontOfWhatWasTypedMeanwhile() {
        #expect(MessageBox.draft(afterFailing: "lunch?", typedMeanwhile: "") == "lunch?")
        #expect(MessageBox.draft(afterFailing: "lunch?", typedMeanwhile: "at noon") == "lunch?\nat noon")
    }

    @Test func seeingTheNewestMessageMarksTheChannelRead() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let general = try #require(try await acme.channels().first { $0.name == "general" })
        let sent = try await acme.sendMessage(channel: general.id, text: "lunch at noon?", replyTo: nil)
        let model = ChannelModel(workspace: acme, channelId: general.id)
        #expect(general.lastRead == nil)

        await model.markSeen(sent)

        let after = try #require(try await acme.channels().first { $0.id == general.id })
        #expect(after.lastRead != nil)
        #expect(model.problem == nil)
        try await core.close()
    }
}
