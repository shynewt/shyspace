import Foundation
import SwiftUI
import Testing
@testable import Shyspace

struct AppSettingsTests {
    private let suite = "dev.shynewt.shyspace.tests.\(UUID().uuidString)"

    @Test func screenContentShowsUntilChosenAndTheChoiceIsKept() throws {
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }

        #expect(AppSettings(defaults: defaults).hidesScreenContent == false)
        AppSettings(defaults: defaults).hidesScreenContent = true
        #expect(AppSettings(defaults: defaults).hidesScreenContent == true)
    }

    @Test func theAppIsCoveredOnlyWhenChosenAndNotInFront() {
        #expect(isCovered(hides: true, phase: .inactive))
        #expect(isCovered(hides: true, phase: .background))
        #expect(!isCovered(hides: true, phase: .active))
        #expect(!isCovered(hides: false, phase: .inactive))
    }
}
