import Foundation
import Security
import ShyCore
import Testing
@testable import Shyspace

/// Each test has a Keychain service of its own, deleted afterwards, so none sees another's keys.
struct KeychainDeviceKeyStoreTests {
    private let service = "dev.shynewt.shyspace.tests.\(UUID().uuidString)"
    private var keys: KeychainDeviceKeyStore { KeychainDeviceKeyStore(service: service) }
    private let secret = Data((0..<32).map { UInt8($0) })

    @Test func anAccountWithNoKeyReadsAsNone() throws {
        defer { try? keys.deleteAll() }
        #expect(try keys.read(account: "device-key-acme") == nil)
    }

    @Test func aStoredKeyReadsBackAsItWas() throws {
        defer { try? keys.deleteAll() }
        try keys.create(account: "device-key-acme", secret: secret)
        #expect(try keys.read(account: "device-key-acme") == secret)
        #expect(try keys.read(account: "device-key-other") == nil)
    }

    @Test func aSecondKeyForAnAccountIsRefusedAndTheFirstKept() throws {
        defer { try? keys.deleteAll() }
        try keys.create(account: "device-key-acme", secret: secret)
        let other = Data(repeating: 7, count: 32)

        let error = #expect(throws: DeviceKeyStoreError.self) { try keys.create(account: "device-key-acme", secret: other) }

        #expect(try keys.read(account: "device-key-acme") == secret)
        #expect(reason(of: try #require(error)).contains("already has a device key"))
    }

    @Test func aDeletedKeyIsGoneAndDeletingNoKeySucceeds() throws {
        defer { try? keys.deleteAll() }
        try keys.create(account: "device-key-acme", secret: secret)

        try keys.delete(account: "device-key-acme")
        try keys.delete(account: "device-key-acme")

        #expect(try keys.read(account: "device-key-acme") == nil)
    }

    @Test func keysStayOnThisIPhoneAndOpenOnceItWasUnlocked() throws {
        defer { try? keys.deleteAll() }
        try keys.create(account: "device-key-acme", secret: secret)

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: "device-key-acme",
            kSecReturnAttributes as String: true,
        ]
        var result: CFTypeRef?
        #expect(SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess)
        let attributes = try #require(result as? [String: Any])
        #expect(attributes[kSecAttrAccessible as String] as? String == kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly as String)
        #expect(attributes[kSecAttrSynchronizable as String] as? Bool != true)
    }

    @Test func deletingAllRemovesOnlyThisStoresKeys() throws {
        let neighbour = KeychainDeviceKeyStore(service: "\(service).neighbour")
        defer {
            try? keys.deleteAll()
            try? neighbour.deleteAll()
        }
        try keys.create(account: "device-key-acme", secret: secret)
        try keys.create(account: "device-key-globex", secret: secret)
        try neighbour.create(account: "device-key-acme", secret: secret)

        try keys.deleteAll()

        #expect(try keys.read(account: "device-key-acme") == nil)
        #expect(try keys.read(account: "device-key-globex") == nil)
        #expect(try neighbour.read(account: "device-key-acme") == secret)
    }
}
