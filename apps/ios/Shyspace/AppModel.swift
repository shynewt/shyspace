import Foundation
import Observation
import ShyCore

/// The core for the app's life: started once, before anything reads a workspace. Two cores on
/// one folder, with the same device keys, would look to the core like a forked log.
@Observable
final class AppModel {
    enum State: Equatable {
        case starting
        case ready(workspaces: [WorkspaceItem], failures: [OpenFailure])
        case failed(reason: String)
    }

    private(set) var state = State.starting
    @ObservationIgnored private var starting: Task<Void, Never>?
    @ObservationIgnored private var app: ShyApp?
    @ObservationIgnored private let folder: URL
    @ObservationIgnored private let keys: KeychainDeviceKeyStore
    @ObservationIgnored private let makeApp: (String, KeychainDeviceKeyStore) -> ShyApp

    init(
        folder: URL = AppFiles.workspaces,
        keys: KeychainDeviceKeyStore = KeychainDeviceKeyStore(),
        makeApp: @escaping (String, KeychainDeviceKeyStore) -> ShyApp = { ShyApp(dataDir: $0, keyStore: $1, networking: .online) }
    ) {
        self.folder = folder
        self.keys = keys
        self.makeApp = makeApp
    }

    /// An open workspace, or nil if it isn't open (or the core hasn't started).
    func workspace(id: String) -> ShyWorkspace? {
        app?.workspace(workspaceId: id)
    }

    /// Starts the core, or waits for the start already under way.
    func start() async {
        if let starting {
            return await starting.value
        }
        let task = Task { await run() }
        starting = task
        await task.value
    }

    private func run() async {
        do {
            let (folder, keys) = (self.folder, self.keys)
            try await Task.detached {
                try AppFiles.forgetKeysOfEarlierInstalls(in: folder, keys: keys)
                try AppFiles.prepare(folder)
            }.value
            let app = makeApp(folder.path, keys)
            self.app = app
            let failures = try await app.openAll()
            state = .ready(workspaces: try await app.workspaces(), failures: failures)
        } catch {
            state = .failed(reason: reason(of: error))
        }
    }
}
