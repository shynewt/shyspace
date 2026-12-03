import SwiftUI

@main
struct ShyspaceApp: App {
    @State private var model = AppModel()

    var body: some Scene {
        WindowGroup {
            WorkspacesView(model: model)
                .shyTheme()
        }
    }
}
