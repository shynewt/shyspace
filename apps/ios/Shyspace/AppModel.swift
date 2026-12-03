import Foundation
import Observation
import ShyCore

/// The core for the app's life: started once, before anything reads a workspace.
@Observable
final class AppModel {
    enum State: Equatable {
        case starting
        case ready(workspaces: [WorkspaceItem], failures: [OpenFailure])
        case failed(reason: String)
    }

    private(set) var state = State.starting
    private var app: ShyApp?

    func start() async {
        guard app == nil else { return }
        do {
            let folder = AppFiles.workspaces
            let keys = KeychainDeviceKeyStore()
            try await Task.detached {
                try AppFiles.forgetKeysOfEarlierInstalls(in: folder, keys: keys)
                try AppFiles.prepare(folder)
            }.value
            let app = ShyApp(dataDir: folder.path, keyStore: keys, networking: .online)
            self.app = app
            let failures = try await app.openAll()
            state = .ready(workspaces: try await app.workspaces(), failures: failures)
        } catch {
            state = .failed(reason: reason(of: error))
        }
    }
}
