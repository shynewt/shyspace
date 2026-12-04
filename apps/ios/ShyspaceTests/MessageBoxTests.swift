import Foundation
import ShyCore
import Testing
@testable import Shyspace

/// What can be done to a message from a channel's box, seen through the channel's messages.
struct MessageBoxTests {
    private func channelWithOneMessage() async throws -> (TestCore, ChannelModel, Task<Void, Never>) {
        let core = TestCore()
        let acme = try await core.createAcme()
        let general = try #require(try await acme.channels().first { $0.name == "general" })
        _ = try await acme.sendMessage(channel: general.id, text: "lunch at **noon**?", replyTo: nil)
        let model = ChannelModel(workspace: acme, channelId: general.id)
        let following = Task { await model.follow() }
        try await eventually("the message to show") { model.messages.count == 1 }
        return (core, model, following)
    }

    @Test func aReactionCanBeAddedAndTakenBack() async throws {
        let (core, model, following) = try await channelWithOneMessage()
        let message = try #require(model.messages.first)

        await model.box.react(to: message.id, with: "👍", isAdding: true)
        try await eventually("the reaction to show") { model.messages.first?.reactions.map(\.emoji) == ["👍"] }
        #expect(model.messages.first?.reactions.first?.mine == true)

        await model.box.react(to: message.id, with: "👍", isAdding: false)
        try await eventually("the reaction to go") { model.messages.first?.reactions.isEmpty == true }
        following.cancel()
        try await core.close()
    }

    @Test func editingPutsTheTextAsWrittenInTheBoxAndSavesOverTheMessage() async throws {
        let (core, model, following) = try await channelWithOneMessage()
        let message = try #require(model.messages.first)
        #expect(message.canEdit)

        model.box.startEditing(message)
        #expect(model.box.draft == "lunch at **noon**?")

        model.box.draft = "lunch at one?"
        await model.box.submit()

        #expect(model.box.editingId == nil)
        #expect(model.box.draft == "")
        try await eventually("the edit to show") { model.messages.first?.text == "lunch at one?" }
        #expect(model.messages.first?.isEdited == true)
        #expect(model.messages.count == 1)
        following.cancel()
        try await core.close()
    }

    @Test func deletingTheMessageBeingEditedStopsTheEdit() async throws {
        let (core, model, following) = try await channelWithOneMessage()
        let message = try #require(model.messages.first)
        model.box.startEditing(message)

        await model.box.delete(message.id)

        try await eventually("the message to go") { model.messages.isEmpty }
        #expect(model.box.editingId == nil)
        #expect(model.box.draft == "")
        following.cancel()
        try await core.close()
    }
}
