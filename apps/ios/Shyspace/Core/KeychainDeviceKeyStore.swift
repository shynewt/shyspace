import Foundation
import Security
import ShyCore

/// The core's device keys in the iOS Keychain: one generic password per account, never synced
/// and not restored to another iPhone from a backup (`ThisDeviceOnly`), and readable once the
/// iPhone has been unlocked after a restart. Keeps the core's contract: `read` answers nil only
/// when the account has no key, `create` never replaces one, and no key appears in an error.
nonisolated final class KeychainDeviceKeyStore: DeviceKeyStore {
    private let service: String

    init(service: String = "dev.shynewt.shyspace.device-key") {
        self.service = service
    }

    func read(account: String) throws -> Data? {
        var query = item(account: account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        switch status {
        case errSecSuccess:
            guard let secret = result as? Data else { throw failure("the device key for \(account) isn't data", status) }
            return secret
        case errSecItemNotFound:
            return nil
        default:
            throw failure("couldn't read the device key for \(account)", status)
        }
    }

    func create(account: String, secret: Data) throws {
        var newItem = item(account: account)
        newItem[kSecValueData as String] = secret
        newItem[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let status = SecItemAdd(newItem as CFDictionary, nil)
        guard status == errSecSuccess else {
            throw failure(status == errSecDuplicateItem ? "\(account) already has a device key" : "couldn't store the device key for \(account)", status)
        }
    }

    func delete(account: String) throws {
        let status = SecItemDelete(item(account: account) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw failure("couldn't delete the device key for \(account)", status)
        }
    }

    /// Deletes every device key this store holds.
    func deleteAll() throws {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
        ]
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw failure("couldn't delete the device keys", status)
        }
    }

    private func item(account: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecAttrSynchronizable as String: false,
        ]
    }

    private func failure(_ what: String, _ status: OSStatus) -> DeviceKeyStoreError {
        let reason = SecCopyErrorMessageString(status, nil).map { $0 as String } ?? "unknown error"
        return .Failed(reason: "\(what): \(reason) (\(status))")
    }
}
