import Foundation
import Testing
@testable import Shyspace

struct AppFilesTests {
    private let keys = KeychainDeviceKeyStore(service: "dev.shynewt.shyspace.tests.\(UUID().uuidString)")
    private let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
    private let secret = Data(repeating: 1, count: 32)

    @Test func withNoFolderAtAllKeysFromAnEarlierInstallAreDeleted() throws {
        defer { try? keys.deleteAll() }
        try keys.create(account: "device-key-acme", secret: secret)

        try AppFiles.forgetKeysOfEarlierInstalls(in: folder, keys: keys)

        #expect(try keys.read(account: "device-key-acme") == nil)
    }

    @Test func withAnEmptyFolderKeysFromAnEarlierInstallAreDeleted() throws {
        defer {
            try? keys.deleteAll()
            try? FileManager.default.removeItem(at: folder)
        }
        try AppFiles.prepare(folder)
        try keys.create(account: "device-key-acme", secret: secret)

        try AppFiles.forgetKeysOfEarlierInstalls(in: folder, keys: keys)

        #expect(try keys.read(account: "device-key-acme") == nil)
    }

    @Test func withAnythingInTheFolderTheKeysAreKept() throws {
        defer {
            try? keys.deleteAll()
            try? FileManager.default.removeItem(at: folder)
        }
        try AppFiles.prepare(folder)
        try FileManager.default.createDirectory(at: folder.appending(path: "workspaces"), withIntermediateDirectories: false)
        try keys.create(account: "device-key-acme", secret: secret)

        try AppFiles.forgetKeysOfEarlierInstalls(in: folder, keys: keys)

        #expect(try keys.read(account: "device-key-acme") == secret)
    }

    @Test func aFolderThatCantBeCheckedKeepsTheKeysAndSaysSo() throws {
        let parent = folder
        let workspaces = parent.appending(path: "workspaces", directoryHint: .isDirectory)
        defer {
            try? keys.deleteAll()
            try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: parent.path)
            try? FileManager.default.removeItem(at: parent)
        }
        try FileManager.default.createDirectory(at: workspaces.appending(path: "acme"), withIntermediateDirectories: true)
        try keys.create(account: "device-key-acme", secret: secret)
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: parent.path)

        #expect(throws: (any Error).self) { try AppFiles.forgetKeysOfEarlierInstalls(in: workspaces, keys: keys) }

        #expect(try keys.read(account: "device-key-acme") == secret)
    }

    @Test func theFolderIsKeptOutOfBackups() throws {
        defer { try? FileManager.default.removeItem(at: folder) }

        try AppFiles.prepare(folder)

        #expect(try folder.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
    }
}
