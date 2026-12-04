import SwiftUI

/// Your devices in the workspace, and this iPhone's own settings.
struct YouView: View {
    let workspaceId: String
    @Environment(AppSettings.self) private var settings
    @Environment(\.shyColors) private var colors

    var body: some View {
        @Bindable var settings = settings
        List {
            Section("Devices") {
                NavigationLink(value: Route.devices(workspaceId: workspaceId)) {
                    titled("Your devices", detail: "The phones and computers you use shyspace on")
                }
            }
            Section("Privacy") {
                Toggle(isOn: $settings.hidesScreenContent) {
                    titled("Hide screen content", detail: "Shows nothing of shyspace in the app switcher. iOS can't block screenshots or screen recording.")
                }
            }
        }
        .scrollContentBackground(.hidden)
        .background(colors.bg)
        .navigationTitle("You")
    }

    private func titled(_ title: String, detail: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
            Text(detail)
                .font(.footnote)
                .foregroundStyle(colors.textMuted)
        }
    }
}
