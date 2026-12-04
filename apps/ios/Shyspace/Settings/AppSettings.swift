import Foundation
import Observation

/// Settings kept on this iPhone only, never synced.
@Observable
final class AppSettings {
    /// Whether the app switcher shows nothing of the app. Off unless chosen, as on Android.
    var hidesScreenContent: Bool {
        didSet { defaults.set(hidesScreenContent, forKey: Self.hidesScreenContentKey) }
    }

    @ObservationIgnored private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        hidesScreenContent = defaults.bool(forKey: Self.hidesScreenContentKey)
    }

    private static let hidesScreenContentKey = "hides_screen_content"
}
