import Foundation

/// Where the app keeps its workspaces, and what must happen to it before the core opens them.
nonisolated enum AppFiles {
    /// The wipe check below trusts this one folder. Moving it (to an App Group container, say)
    /// needs a migration that runs before that check, and the check must never run in an app
    /// extension, whose Application Support is a different, empty folder.
    static var workspaces: URL {
        URL.applicationSupportDirectory.appending(path: "workspaces", directoryHint: .isDirectory)
    }

    /// Keychain items outlive an uninstall today (Apple doesn't promise it), the app's files
    /// don't. So with no files at all, every
    /// device key left is from an earlier install and nothing can open with it again. A "first
    /// launch" flag isn't used: a wrong flag would delete live keys.
    static func forgetKeysOfEarlierInstalls(in folder: URL, keys: KeychainDeviceKeyStore) throws {
        if try isEmptyOrMissing(folder) {
            try keys.deleteAll()
        }
    }

    /// Makes the folder if it's missing and keeps it out of backups: a backup doesn't restore the
    /// device keys to another iPhone, so a restored copy couldn't be opened.
    static func prepare(_ folder: URL) throws {
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        var marked = folder
        try marked.setResourceValues(values)
    }

    /// Missing only when the system says there's no such folder: a folder it couldn't check
    /// must never count as empty, or every key would be deleted for good.
    private static func isEmptyOrMissing(_ folder: URL) throws -> Bool {
        do {
            return try FileManager.default.contentsOfDirectory(atPath: folder.path).isEmpty
        } catch CocoaError.fileReadNoSuchFile {
            return true
        }
    }
}
