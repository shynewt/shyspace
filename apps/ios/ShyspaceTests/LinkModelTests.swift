import Foundation
import ShyCore
import Testing
@testable import Shyspace

struct LinkModelTests {
    @Test func aWholeCodeIsTakenTheNumberShowsAndTheHandOverLeadsToReading() async throws {
        let linking = FakeLinking()
        let handover = Gate()
        linking.onHandover = {
            await handover.pass()
            return "acme-id"
        }
        let model = LinkModel(linking: linking)

        let linkingRun = Task { await model.codeChanged(FakeLinking.wholeCode) }
        try await eventually("the number") { model.step == .checking(number: "123456") }
        handover.open()
        await linkingRun.value

        #expect(model.step == .reading(workspaceId: "acme-id"))
    }

    @Test func aPartCodeWaitsForTheRest() async {
        let model = LinkModel(linking: FakeLinking())

        await model.codeChanged("shy-link-wh")

        #expect(model.step == .enterCode(problem: nil))
    }

    @Test func aCodeHandedInThatTheCoreRefusesSaysWhy() async {
        let model = LinkModel(linking: FakeLinking())

        await model.codeSubmitted("not a code")

        #expect(model.step == .enterCode(problem: "That isn't a whole link code."))
    }

    @Test func anAnswerThatTakesLongSaysSo() async throws {
        let linking = FakeLinking()
        let answer = Gate()
        linking.onBeginLink = { _ in
            await answer.pass()
            return .showNumber("123456")
        }
        let model = LinkModel(linking: linking, takingLongAfter: .milliseconds(50))

        let linkingRun = Task { await model.codeChanged(FakeLinking.wholeCode) }
        try await eventually("the taking-long line") { model.step == .connecting(isTakingLong: true) }
        answer.open()
        await linkingRun.value
    }

    @Test func aLinkThatEndsSaysWhyAndCanStartAgain() async {
        let linking = FakeLinking()
        linking.onBeginLink = { _ in throw ShyError.Failed(reason: "Your computer said this wasn't you.") }
        let model = LinkModel(linking: linking)

        await model.codeSubmitted(FakeLinking.wholeCode)
        #expect(model.step == .ended(reason: "Your computer said this wasn't you."))

        model.startAgain()
        #expect(model.step == .enterCode(problem: nil))
    }

    @Test func aResumedLinkAsksAgainUntilItHasANumber() async throws {
        let linking = FakeLinking()
        var answers: [CheckAfterRestart] = [.unreachable, .notYet, .code(code: "654321")]
        linking.onRecheck = { answers.removeFirst() }
        let handover = Gate()
        linking.onHandover = {
            await handover.pass()
            return "acme-id"
        }
        let model = LinkModel(linking: linking, resuming: .notYet, recheckEvery: .milliseconds(5))

        let resuming = Task { await model.resume() }
        try await eventually("the number") { model.step == .checking(number: "654321") }
        handover.open()
        await resuming.value

        #expect(model.step == .reading(workspaceId: "acme-id"))
    }

    @Test func aResumedLinkNeverShowsTheCodeStepSoTheCameraStaysOff() {
        let model = LinkModel(linking: FakeLinking(), resuming: .notYet)

        #expect(model.step == .connecting(isTakingLong: false))
    }

    @Test func leavingPartWayStopsTheLinkButLeavingBeforeOneStartedDoesNot() async throws {
        let linking = FakeLinking()
        let handover = Gate()
        linking.onHandover = {
            await handover.pass()
            return "acme-id"
        }
        let model = LinkModel(linking: linking)
        #expect(await model.stop() == nil)
        #expect(linking.cancelCount == 0)

        let linkingRun = Task { await model.codeChanged(FakeLinking.wholeCode) }
        try await eventually("the number") { model.step == .checking(number: "123456") }

        #expect(await model.stop() == .stopped)
        #expect(linking.cancelCount == 1)
        handover.open()
        await linkingRun.value
    }
}
