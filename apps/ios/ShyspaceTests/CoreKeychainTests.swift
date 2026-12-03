import Foundation
import ShyCore
import Testing
@testable import Shyspace

struct CoreKeychainTests {
    @Test func aWorkspaceOpensAgainWithItsKeyFromTheKeychain() async throws {
        let keys = KeychainDeviceKeyStore(service: "dev.shynewt.shyspace.tests.\(UUID().uuidString)")
        let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
        defer {
            try? keys.deleteAll()
            try? FileManager.default.removeItem(at: folder)
        }
        let workspaceId = try await createAcme(in: folder, keys: keys)

        let after = ShyApp.withMemoryBucket(dataDir: folder.path, keyStore: keys, networking: .offline)
        let failures = try await after.openAll()

        #expect(failures.isEmpty, "\(failures)")
        #expect(try await after.workspaces().map(\.workspaceId) == [workspaceId])
        #expect(after.workspace(workspaceId: workspaceId) != nil)
    }

    /// Makes a workspace with an app that then closes it, as when the app quits.
    private func createAcme(in folder: URL, keys: KeychainDeviceKeyStore) async throws -> String {
        let unused = BucketSettings(endpoint: "http://unused", region: "us-east-1", bucket: "unused", accessKeyId: "unused", secretAccessKey: "unused-secret")
        let app = ShyApp.withMemoryBucket(dataDir: folder.path, keyStore: keys, networking: .offline)
        let acme = try await app.createWorkspace(workspaceName: "Acme", memberName: "Ada", bucket: unused)
        try await app.closeAll()
        return acme.workspaceId()
    }
}
