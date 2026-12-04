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
