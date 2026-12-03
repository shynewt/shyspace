import Foundation
import ShyCore
import Testing
@testable import Shyspace

/// What the app keeps doing about a link once the link screen is gone.
struct AppModelLinkTests {
    private let keys = KeychainDeviceKeyStore(service: "dev.shynewt.shyspace.tests.\(UUID().uuidString)")
    private let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
    private let linking = FakeLinking()

    private func makeModel() -> AppModel {
        AppModel(folder: folder, keys: keys, makeApp: { dataDir, keys in
            ShyApp.withMemoryBucket(dataDir: dataDir, keyStore: keys, networking: .offline)
        }, makeLinking: { [linking] _ in linking })
    }

    private func cleanUp() {
        try? keys.deleteAll()
        try? FileManager.default.removeItem(at: folder)
    }

    @Test func aLinkARestartInterruptedGoesToTheLinkScreenOnce() async {
        defer { cleanUp() }
        linking.onResume = { .waiting(.notYet) }
        let model = makeModel()

        await model.start()

        #expect(model.hasInterruptedLink)
        #expect(model.takeInterruptedLink() == .notYet)
        #expect(model.takeInterruptedLink() == nil)
    }

    @Test func aPickUpThatFailsSaysWhyAndTheAppStillStarts() async {
        defer { cleanUp() }
        linking.onResume = { throw ShyError.Failed(reason: "The link couldn't be picked up.") }
        let model = makeModel()

        await model.start()

        #expect(model.linkProblem == "The link couldn't be picked up.")
        #expect(model.state == .ready(workspaces: [], failures: []))
    }

    @Test func aLinkBeingReadWaitsToBeAddedThenScreensLookAgain() async throws {
        defer { cleanUp() }
        let added = Gate()
        linking.onResume = { .reading(workspaceId: "acme-id") }
        linking.onWaitUntilLinked = { await added.pass() }
        let model = makeModel()
        await model.start()
        let before = model.generation

        added.open()

        try await eventually("screens to look again") { model.generation > before }
        #expect(model.linkProblem == nil)
    }

    @Test func waitingToBeAddedThatFailsSaysWhy() async throws {
        defer { cleanUp() }
        linking.onResume = { .reading(workspaceId: "acme-id") }
        linking.onWaitUntilLinked = { throw ShyError.Failed(reason: "Your workspace stopped this link.") }
        let model = makeModel()

        await model.start()

        try await eventually("the reason") { model.linkProblem == "Your workspace stopped this link." }
    }

    @Test func leavingTheLinkScreenJustAfterBeingAddedShowsTheWorkspace() async {
        defer { cleanUp() }
        let model = makeModel()
        await model.start()
        let before = model.generation

        await model.linkStopped(.alreadyJoined(workspaceId: "acme-id"))
        #expect(model.generation == before + 1)

        await model.linkStopped(.stopped)
        #expect(model.generation == before + 1)
    }
}
