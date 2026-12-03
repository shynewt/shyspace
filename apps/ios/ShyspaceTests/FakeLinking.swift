import Foundation
import ShyCore
@testable import Shyspace

/// The core's link calls as each test sets them. A step that should wait does so until the test
/// lets it go through its gate.
final class FakeLinking: PhoneLinking {
    var onReadLinkCode: (String) throws -> String = { text in
        guard text == FakeLinking.wholeCode else { throw ShyError.Failed(reason: "That isn't a whole link code.") }
        return "Acme"
    }
    var onBeginLink: (String) async throws -> LinkCheck = { _ in .showNumber("123456") }
    var onHandover: () async throws -> String = { "acme-id" }
    var onRecheck: () async throws -> CheckAfterRestart = { .notYet }
    var onResume: () async throws -> PickedUpLink? = { nil }
    var onWaitUntilLinked: () async throws -> Void = {}
    var stopOutcome = StopOutcome.stopped
    private(set) var cancelCount = 0

    static let wholeCode = "shy-link-whole-code"

    func readLinkCode(_ text: String) throws -> String { try onReadLinkCode(text) }
    func beginLink(code: String) async throws -> LinkCheck { try await onBeginLink(code) }
    func waitForLinkHandover() async throws -> String { try await onHandover() }
    func waitUntilLinked() async throws { try await onWaitUntilLinked() }
    func cancelLink() async throws -> StopOutcome {
        cancelCount += 1
        return stopOutcome
    }
    func resumeLink() async throws -> PickedUpLink? { try await onResume() }
    func recheckLink() async throws -> CheckAfterRestart { try await onRecheck() }
}

/// Holds a step until the test opens it.
final class Gate {
    private var waiting: [CheckedContinuation<Void, Never>] = []
    private var isOpen = false

    func pass() async {
        if isOpen { return }
        await withCheckedContinuation { waiting.append($0) }
    }

    func open() {
        isOpen = true
        waiting.forEach { $0.resume() }
        waiting = []
    }
}
