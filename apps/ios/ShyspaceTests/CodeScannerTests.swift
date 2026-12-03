import Testing
@testable import Shyspace

struct CodeScannerTests {
    @Test func onlyACodeUnlikeTheLastOneCounts() {
        var codes = RepeatedCodes()

        let answers = ["first", "first", "second", "first"].map { codes.isNew($0) }

        #expect(answers == [true, false, true, true])
    }
}

struct CodeToHandOnTests {
    private func isLinkCode(_ text: String) -> Bool { text.hasPrefix("shy-link") }

    @Test func aLinkCodeAmongTheCodesInViewGoesOnFirst() {
        #expect(codeToHandOn(["a menu", "shy-link-1", "a poster"], isLinkCode: isLinkCode) == "shy-link-1")
    }

    @Test func anyOtherCodeGoesOnForTheCoreToSayWhyItWontDo() {
        #expect(codeToHandOn([nil, "  ", "a menu", "a poster"], isLinkCode: isLinkCode) == "a menu")
    }

    @Test func codesWithNoTextHandOnNothing() {
        #expect(codeToHandOn([nil, ""], isLinkCode: isLinkCode) == nil)
    }
}
