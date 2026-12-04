import Foundation
import ShyCore
import Testing
@testable import Shyspace

struct AppModelTests {
    private let keys = KeychainDeviceKeyStore(service: "dev.shynewt.shyspace.tests.\(UUID().uuidString)")
    private let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)

    @Test func startingTwiceAtOnceMakesOneCore() async throws {
        defer {
            try? keys.deleteAll()
            try? FileManager.default.removeItem(at: folder)
        }
        var coresMade = 0
        weak var madeCore: ShyApp?
        let model = AppModel(folder: folder, keys: keys) { dataDir, keys in
            coresMade += 1
            let core = ShyApp.withMemoryBucket(dataDir: dataDir, keyStore: keys, networking: .offline)
            madeCore = core
            return core
        }

        async let first: Void = model.start()
        async let second: Void = model.start()
        _ = await (first, second)

        #expect(coresMade == 1)
        #expect(model.state == .ready(workspaces: [], failures: []))
        #expect(madeCore != nil, "the model keeps its core running")
    }
}

struct WorkspaceToShowTests {
    private func item(_ id: String, isReading: Bool = false) -> WorkspaceItem {
        WorkspaceItem(workspaceId: id, name: id, icon: nil, isLive: true, isMuted: false, isReading: isReading)
    }

    @Test func aWorkspaceStillBeingReadShowsBeforeTheFirstListed() {
        #expect(workspaceToShow(listed: [item("acme"), item("linked", isReading: true)], failures: []) == "linked")
        #expect(workspaceToShow(listed: [item("acme"), item("beta")], failures: []) == "acme")
    }

    @Test func nothingShowsWhenThereIsNoneOrTheChosenOneFailedToOpen() {
        #expect(workspaceToShow(listed: [], failures: []) == nil)
        #expect(workspaceToShow(listed: [item("acme"), item("beta")], failures: [OpenFailure(workspaceId: "acme", reason: "locked")]) == nil)
    }
}
