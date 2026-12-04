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
    /// Why waiting to be added after a link stopped, in the core's words.
    private(set) var linkProblem: String?
    /// Why the last removal of a workspace from this iPhone failed.
    private(set) var removeProblem: String?
    /// Goes up when a linked workspace gives way to the joined one, so screens holding the
    /// reading one look it up again.
    private(set) var generation = 0
    /// A link a restart interrupted, still waiting for its hand-over: for the link screen to
    /// take, once.
    @ObservationIgnored private var interruptedLink: CheckAfterRestart?
    @ObservationIgnored private var waitingToBeAdded: Task<Void, Never>?
    @ObservationIgnored private var followingReading: Task<Void, Never>?
    @ObservationIgnored private var starting: Task<Void, Never>?
    @ObservationIgnored private var app: ShyApp?
    @ObservationIgnored private let folder: URL
    @ObservationIgnored private let keys: KeychainDeviceKeyStore
    @ObservationIgnored private let makeApp: (String, KeychainDeviceKeyStore) -> ShyApp
    @ObservationIgnored private let makeLinking: (ShyApp) -> any PhoneLinking

    init(
        folder: URL = AppFiles.workspaces,
        keys: KeychainDeviceKeyStore = KeychainDeviceKeyStore(),
        makeApp: @escaping (String, KeychainDeviceKeyStore) -> ShyApp = { ShyApp(dataDir: $0, keyStore: $1, networking: .online) },
        makeLinking: @escaping (ShyApp) -> any PhoneLinking = CoreLinking.init
    ) {
        self.folder = folder
        self.keys = keys
        self.makeApp = makeApp
        self.makeLinking = makeLinking
    }

    /// An open workspace, or nil if it isn't open (or the core hasn't started).
    func workspace(id: String) -> ShyWorkspace? {
        _ = generation
        return app?.workspace(workspaceId: id)
    }

    /// The workspace the tabs show; nil while starting, when there's none, or when it failed to open.
    var shownWorkspace: ShyWorkspace? {
        guard case .ready(let workspaces, let failures) = state,
              let id = workspaceToShow(listed: workspaces, failures: failures) else { return nil }
        return workspace(id: id)
    }

    /// Deletes a workspace from this iPhone (its folder, then its device key), then opens the
    /// workspaces again. Everyone else keeps it. The tabs stop showing it first: the core deletes
    /// only a workspace nothing holds open, and waits a few seconds for screens to let go.
    func removeFromDevice(_ workspaceId: String) async {
        guard let app else { preconditionFailure("only a started core lists workspaces to remove") }
        state = .starting
        do {
            try await app.leave(workspaceId: workspaceId)
            removeProblem = nil
        } catch {
            removeProblem = reason(of: error)
        }
        do {
            let failures = try await app.openAll()
            state = .ready(workspaces: try await app.workspaces(), failures: failures)
        } catch {
            state = .failed(reason: reason(of: error))
        }
    }

    /// The core's link calls, once it has started.
    var linking: (any PhoneLinking)? {
        app.map(makeLinking)
    }

    /// The link a restart interrupted, handed out once.
    func takeInterruptedLink() -> CheckAfterRestart? {
        defer { interruptedLink = nil }
        return interruptedLink
    }

    /// After a link's hand-over: the workspace shows, and the app waits here, for as long as it
    /// takes, until the workspace adds this iPhone.
    func linked(workspaceId: String) async {
        await refresh()
        followReading(workspaceId)
        waitUntilAdded()
    }

    /// The person left the link screen part way. If the workspace had added this iPhone just
    /// before, it stays, joined, and shows.
    func linkStopped(_ outcome: StopOutcome) async {
        guard case .alreadyJoined = outcome else { return }
        generation += 1
        await refresh()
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
            await pickUpInterruptedLink()
            state = .ready(workspaces: try await app.workspaces(), failures: failures)
        } catch {
            state = .failed(reason: reason(of: error))
        }
    }

    private func pickUpInterruptedLink() async {
        guard let linking else { return }
        do {
            switch try await linking.resumeLink() {
            case .waiting(let check):
                interruptedLink = check
            case .reading(let workspaceId):
                followReading(workspaceId)
                waitUntilAdded()
            case nil:
                break
            }
        } catch {
            linkProblem = reason(of: error)
        }
    }

    private func waitUntilAdded() {
        guard waitingToBeAdded == nil, let linking else { return }
        linkProblem = nil
        waitingToBeAdded = Task {
            do {
                try await linking.waitUntilLinked()
                generation += 1
            } catch {
                linkProblem = reason(of: error)
            }
            await refresh()
            waitingToBeAdded = nil
        }
    }

    /// Follows a workspace being read until it closes: the joined one has taken its place, or
    /// the link ended another way. Either way screens look it up again.
    private func followReading(_ workspaceId: String) {
        guard let workspace = app?.workspace(workspaceId: workspaceId) else { return }
        followingReading?.cancel()
        followingReading = Task {
            for await change in workspace.changes() {
                if case .readingClosed = change { break }
            }
            guard !Task.isCancelled else { return }
            generation += 1
            await refresh()
        }
    }

    private func refresh() async {
        guard let app, case .ready(_, let failures) = state else { return }
        do {
            state = .ready(workspaces: try await app.workspaces(), failures: failures)
        } catch {
            state = .failed(reason: reason(of: error))
        }
    }
}

/// The workspace the tabs open on: one this iPhone is still reading, as a link just opened it, or
/// else the first listed. Nil when that one failed to open, or there's none.
func workspaceToShow(listed: [WorkspaceItem], failures: [OpenFailure]) -> String? {
    guard let chosen = listed.first(where: \.isReading) ?? listed.first else { return nil }
    return failures.contains { $0.workspaceId == chosen.workspaceId } ? nil : chosen.workspaceId
}
