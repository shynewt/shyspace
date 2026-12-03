import ShyCore

/// Linking this iPhone to a person's account, as the core offers it: one link at a time, one
/// call per step. Each call fails with the core's own words for the person.
protocol PhoneLinking {
    /// The name of the workspace a whole link code that hasn't run out links into. Reads nothing
    /// but the text, so it's fine on every keystroke.
    func readLinkCode(_ text: String) throws -> String

    /// Starts linking with the code the person's other device shows, and waits until that
    /// device opens the request.
    func beginLink(code: String) async throws -> LinkCheck

    /// Waits until the other device hands this iPhone what it needs; returns the workspace it
    /// can now read.
    func waitForLinkHandover() async throws -> String

    /// Waits, for as long as it takes, until the workspace adds this iPhone; it can then send.
    func waitUntilLinked() async throws

    /// Stops the link for good, a running step too; nothing is kept. Not for closing the app.
    func cancelLink() async throws -> StopOutcome

    /// A link a restart interrupted, after the workspaces opened; nil if there is none.
    func resumeLink() async throws -> PickedUpLink?

    /// Where a resumed link stands now, before its hand-over.
    func recheckLink() async throws -> CheckAfterRestart
}

/// What the other device answered once it opened this iPhone's request.
enum LinkCheck: Equatable {
    /// The person taps this number on their other device.
    case showNumber(String)
    /// The person confirmed before this iPhone showed the number.
    case alreadyConfirmed
}

/// How stopping a link ended.
enum StopOutcome: Equatable {
    /// Stopped, and what it held wiped.
    case stopped
    /// The workspace had added this iPhone just before: it stays, joined.
    case alreadyJoined(workspaceId: String)
    /// The app was closing: the link is kept for the next start.
    case putAside
}

/// Where a link a restart interrupted stands.
enum PickedUpLink: Equatable {
    /// Still waiting for the hand-over: the link screen picks it up from this check.
    case waiting(CheckAfterRestart)
    /// Reading the workspace, and waiting to be added.
    case reading(workspaceId: String)
}

/// `PhoneLinking` through the core's link calls.
struct CoreLinking: PhoneLinking {
    let app: ShyApp

    func readLinkCode(_ text: String) throws -> String {
        try app.readLinkCode(text: text).workspaceName
    }

    func beginLink(code: String) async throws -> LinkCheck {
        switch try await app.beginLink(code: code, platform: .ios) {
        case .code(let number):
            return .showNumber(number)
        case .confirmed:
            return .alreadyConfirmed
        case .someoneElse:
            // The core ends such a link with its own words for the person instead.
            preconditionFailure("the core answered a link someone else used as a check")
        }
    }

    func waitForLinkHandover() async throws -> String {
        try await app.waitForLinkHandover().workspaceId()
    }

    func waitUntilLinked() async throws {
        _ = try await app.waitUntilLinked()
    }

    func cancelLink() async throws -> StopOutcome {
        switch try await app.cancelLink() {
        case .stopped:
            return .stopped
        case .alreadyJoined(let workspace):
            return .alreadyJoined(workspaceId: workspace.workspaceId())
        case .putAside:
            return .putAside
        }
    }

    func resumeLink() async throws -> PickedUpLink? {
        switch try await app.resumeLink() {
        case nil:
            return nil
        case .waiting(let check):
            return .waiting(check)
        case .reading(let workspace):
            return .reading(workspaceId: workspace.workspaceId())
        }
    }

    func recheckLink() async throws -> CheckAfterRestart {
        try await app.recheckLink()
    }
}
