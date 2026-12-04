import ShyCore
import SwiftUI

/// The tabs once a workspace shows: its channels, what needs your attention, and you.
struct MainTabs<Destination: View>: View {
    let destination: (Route) -> Destination
    @State private var activity: ActivityModel
    private let workspace: ShyWorkspace

    init(workspace: ShyWorkspace, @ViewBuilder destination: @escaping (Route) -> Destination) {
        self.workspace = workspace
        self.destination = destination
        _activity = State(initialValue: ActivityModel(workspace: workspace))
    }

    var body: some View {
        TabView {
            Tab("Home", systemImage: "house") {
                NavigationStack {
                    ChannelsView(workspace: workspace)
                        .navigationDestination(for: Route.self, destination: destination)
                }
            }
            Tab("Activity", systemImage: "tray") {
                NavigationStack {
                    ActivityView(model: activity)
                        .navigationDestination(for: Route.self, destination: destination)
                }
            }
            .badge(activity.attention.count)
            Tab("You", systemImage: "person") {
                NavigationStack {
                    YouView(workspaceId: workspace.workspaceId())
                        .navigationDestination(for: Route.self, destination: destination)
                }
            }
        }
        // Followed here, not by the Activity screen, so the tab's count stays current on any tab.
        .task { await activity.follow() }
    }
}

/// Your settings: for now, the devices you use shyspace on.
private struct YouView: View {
    let workspaceId: String
    @Environment(\.shyColors) private var colors

    var body: some View {
        List {
            Section("Devices") {
                NavigationLink(value: Route.devices(workspaceId: workspaceId)) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Your devices")
                        Text("The phones and computers you use shyspace on")
                            .font(.footnote)
                            .foregroundStyle(colors.textMuted)
                    }
                }
            }
        }
        .scrollContentBackground(.hidden)
        .background(colors.bg)
        .navigationTitle("You")
    }
}
