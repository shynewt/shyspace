import Foundation
import ShyCore
@testable import Shyspace

/// A core on an in-memory bucket, with its own folder and Keychain service.
struct TestCore {
    let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
    let keys = KeychainDeviceKeyStore(service: "dev.shynewt.shyspace.tests.\(UUID().uuidString)")
    let app: ShyApp

    init() {
        app = ShyApp.withMemoryBucket(dataDir: folder.path, keyStore: keys, networking: .offline)
    }

    /// A workspace with Ada as its admin and only #general.
    func createAcme() async throws -> ShyWorkspace {
        let unused = BucketSettings(endpoint: "http://unused", region: "us-east-1", bucket: "unused", accessKeyId: "unused", secretAccessKey: "unused-secret")
        return try await app.createWorkspace(workspaceName: "Acme", memberName: "Ada", bucket: unused)
    }

    /// Closes the workspaces and removes everything the core wrote.
    func close() async throws {
        try await app.closeAll()
        try? keys.deleteAll()
        try? FileManager.default.removeItem(at: folder)
    }
}

struct TimedOut: Error, CustomStringConvertible {
    let waitingFor: String
    var description: String { "timed out waiting for \(waitingFor)" }
}

/// Waits until `condition` holds, letting the main actor run meanwhile.
func eventually(_ waitingFor: String, timeout: Duration = .seconds(5), _ condition: () -> Bool) async throws {
    let deadline = ContinuousClock.now + timeout
    while !condition() {
        guard ContinuousClock.now < deadline else { throw TimedOut(waitingFor: waitingFor) }
        try await Task.sleep(for: .milliseconds(10))
    }
}
