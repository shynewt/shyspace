import SwiftUI

@main
struct ShyspaceApp: App {
    @State private var model = AppModel()
    @State private var settings = AppSettings()

    var body: some Scene {
        WindowGroup {
            WorkspacesView(model: model)
                .switcherCover(hides: settings.hidesScreenContent)
                .environment(settings)
                .shyTheme()
        }
    }
}
