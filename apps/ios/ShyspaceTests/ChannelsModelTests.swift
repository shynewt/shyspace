import Foundation
import ShyCore
import Testing
@testable import Shyspace

struct ChannelsModelTests {
    @Test func theChannelsYoureInShow() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let model = ChannelsModel(workspace: acme)
        let following = Task { await model.follow() }

        try await eventually("the channels to load") { !model.isLoading }

        #expect(model.list.channels.map(\.name) == ["general"])
        #expect(model.list.direct.isEmpty)
        #expect(model.members.map(\.name) == ["Ada"])
        #expect(model.privateAccess == .ready)
        #expect(model.problem == nil)
        following.cancel()
        try await core.close()
    }

    @Test func eachWaitSaysWhatItWaitsFor() {
        #expect(privateAccessLine(.notAdded) == "Private channels and DMs arrive once your workspace adds this phone.")
        #expect(privateAccessLine(.awaitingSecrets) == "Private channels and DMs arrive shortly.")
        #expect(privateAccessLine(.removed) == "This phone was removed from the workspace.")
        #expect(privateAccessLine(.ready) == nil)
    }
}
