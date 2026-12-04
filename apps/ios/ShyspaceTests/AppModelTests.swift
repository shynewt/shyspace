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

    @Test func aWorkspaceThatWontOpenCanBeRemovedFromThisIPhone() async throws {
        defer {
            try? keys.deleteAll()
            try? FileManager.default.removeItem(at: folder)
        }
        let before = ShyApp.withMemoryBucket(dataDir: folder.path, keyStore: keys, networking: .offline)
        let unused = BucketSettings(endpoint: "http://unused", region: "us-east-1", bucket: "unused", accessKeyId: "unused", secretAccessKey: "unused-secret")
        let workspaceId = try await before.createWorkspace(workspaceName: "Acme", memberName: "Ada", bucket: unused).workspaceId()
        try await before.closeAll()
        // Without its device key, the workspace can't open.
        try keys.deleteAll()
        let model = AppModel(folder: folder, keys: keys) { dataDir, keys in
            ShyApp.withMemoryBucket(dataDir: dataDir, keyStore: keys, networking: .offline)
        }
        await model.start()
        guard case .ready(let workspaces, let failures) = model.state else {
            Issue.record("the core didn't start: \(model.state)")
            return
        }
        #expect(workspaces.map(\.name) == ["Acme"])
        #expect(failures.map(\.workspaceId) == [workspaceId])

        await model.removeFromDevice(workspaceId)

        #expect(model.removeProblem == nil)
        #expect(model.state == .ready(workspaces: [], failures: []))
    }

    @Test func theWorkspaceShownIsRemovedOnceTheTabsLetGoOfIt() async throws {
        defer {
            try? keys.deleteAll()
            try? FileManager.default.removeItem(at: folder)
        }
        let before = ShyApp.withMemoryBucket(dataDir: folder.path, keyStore: keys, networking: .offline)
        let unused = BucketSettings(endpoint: "http://unused", region: "us-east-1", bucket: "unused", accessKeyId: "unused", secretAccessKey: "unused-secret")
        _ = try await before.createWorkspace(workspaceName: "Acme", memberName: "Ada", bucket: unused)
        try await before.closeAll()
        let model = AppModel(folder: folder, keys: keys) { dataDir, keys in
            ShyApp.withMemoryBucket(dataDir: dataDir, keyStore: keys, networking: .offline)
        }
        await model.start()
        // As the tabs do: they hold the workspace for as long as it shows.
        var heldByTheTabs = model.shownWorkspace
        let workspaceId = try #require(heldByTheTabs).workspaceId()

        let removal = Task { await model.removeFromDevice(workspaceId) }
        try await eventually("the tabs to be told to let go") { model.shownWorkspace == nil }
        heldByTheTabs = nil
        await removal.value

        #expect(heldByTheTabs == nil)
        #expect(model.removeProblem == nil)
        #expect(model.state == .ready(workspaces: [], failures: []))
    }
}

struct RemoveLabelTests {
    @Test func theButtonNamesItsWorkspaceOnlyWhenSeveralWontOpen() {
        #expect(removeLabel(name: "Acme", amongFailed: 1) == "Remove from this device")
        #expect(removeLabel(name: "Acme", amongFailed: 2) == "Remove Acme from this device")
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
