import Foundation
import Observation
import os
import ShyCore

/// Linking this iPhone, from the code to reading: each step of `PhoneLinking` in turn.
@Observable
final class LinkModel {
    private(set) var step = LinkStep.enterCode(problem: nil)
    @ObservationIgnored private let linking: any PhoneLinking
    @ObservationIgnored private let takingLongAfter: Duration
    @ObservationIgnored private let recheckEvery: Duration
    @ObservationIgnored private var takingLongTimer: Task<Void, Never>?
    @ObservationIgnored private var interrupted: CheckAfterRestart?

    /// `resuming` is a link a restart interrupted: the model starts as connecting, so the code
    /// step (and its camera) never shows, and `resume()` picks it up.
    init(
        linking: any PhoneLinking,
        resuming: CheckAfterRestart? = nil,
        takingLongAfter: Duration = .seconds(15),
        recheckEvery: Duration = .seconds(3)
    ) {
        self.linking = linking
        self.takingLongAfter = takingLongAfter
        self.recheckEvery = recheckEvery
        interrupted = resuming
        if resuming != nil { step = .connecting(isTakingLong: false) }
    }

    /// Whether `text` is a whole link code that hasn't run out, as the core reads it.
    func isWholeCode(_ text: String) -> Bool {
        (try? linking.readLinkCode(text)) != nil
    }

    /// The code field changed: a code is taken as soon as it's whole, typed or pasted. Returns
    /// once the link has reached reading or ended.
    func codeChanged(_ text: String) async {
        guard case .enterCode = step, isWholeCode(text) else { return }
        await link(code: text)
    }

    /// A code was handed in (pasted, or typed and Return): taken, or the core says why not.
    func codeSubmitted(_ text: String) async {
        guard case .enterCode = step else { return }
        do {
            _ = try linking.readLinkCode(text)
        } catch {
            step = .enterCode(problem: reason(of: error))
            return
        }
        await link(code: text)
    }

    /// Picks up the link a restart interrupted, once, still waiting for its hand-over, from where
    /// its check stood; asks again until there's a number or it's confirmed.
    func resume() async {
        guard var check = interrupted else { return }
        interrupted = nil
        connect()
        while true {
            switch check {
            case .code(let number):
                step = .checking(number: number)
                return await awaitHandover()
            case .confirmed:
                return await awaitHandover()
            case .unreachable:
                if case .connecting = step { step = .connecting(isTakingLong: true) }
            case .notYet:
                break
            }
            do {
                try await Task.sleep(for: recheckEvery)
                check = try await linking.recheckLink()
            } catch is CancellationError {
                return
            } catch {
                return end(error)
            }
        }
    }

    /// After the link ended: back to entering a code.
    func startAgain() {
        guard case .ended = step else { return }
        step = .enterCode(problem: nil)
    }

    /// The person left the link screen part way: the link stops for good, and nothing is kept.
    /// The core stops a running step itself, which then ends as usual. Only for leaving the
    /// screen: closing the app keeps the link, to pick up at the next start.
    func stop() async -> StopOutcome? {
        switch step {
        case .connecting, .checking:
            break
        default:
            return nil
        }
        do {
            return try await linking.cancelLink()
        } catch {
            // The screen is closing, so a failure can only go to the log.
            Self.log.warning("couldn't stop linking: \(reason(of: error), privacy: .public)")
            return nil
        }
    }

    private func link(code: String) async {
        connect()
        let check: LinkCheck
        do {
            check = try await linking.beginLink(code: code)
        } catch {
            // The code read as whole, so a failure from here on is the link ending.
            return end(error)
        }
        if case .showNumber(let number) = check { step = .checking(number: number) }
        await awaitHandover()
    }

    /// Shows the wait for the other device's answer, and after a while that it's taking long.
    private func connect() {
        takingLongTimer?.cancel()
        step = .connecting(isTakingLong: false)
        takingLongTimer = Task { [takingLongAfter] in
            guard (try? await Task.sleep(for: takingLongAfter)) != nil else { return }
            if step == .connecting(isTakingLong: false) { step = .connecting(isTakingLong: true) }
        }
    }

    private func awaitHandover() async {
        do {
            let workspaceId = try await linking.waitForLinkHandover()
            takingLongTimer?.cancel()
            step = .reading(workspaceId: workspaceId)
        } catch {
            end(error)
        }
    }

    private func end(_ error: any Error) {
        takingLongTimer?.cancel()
        step = .ended(reason: reason(of: error))
    }

    private static let log = Logger(subsystem: "dev.shynewt.shyspace", category: "linking")
}
