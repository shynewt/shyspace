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
        #expect(model.problem == nil)
        following.cancel()
        try await core.close()
    }
}
