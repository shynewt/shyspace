import ShyCore
import SwiftUI

/// The tabs once a workspace shows: its channels, what needs your attention, and you.
struct MainTabs<Destination: View>: View {
    let destination: (Route) -> Destination
    /// Why the last removal of a workspace from this iPhone failed.
    let removeProblem: String?
    let onRemoveFromDevice: () -> Void
    @State private var activity: ActivityModel
    private let workspace: ShyWorkspace

    init(
        workspace: ShyWorkspace,
        removeProblem: String?,
        @ViewBuilder destination: @escaping (Route) -> Destination,
        onRemoveFromDevice: @escaping () -> Void
    ) {
        self.workspace = workspace
        self.removeProblem = removeProblem
        self.destination = destination
        self.onRemoveFromDevice = onRemoveFromDevice
        _activity = State(initialValue: ActivityModel(workspace: workspace))
    }

    var body: some View {
        TabView {
            Tab("Home", systemImage: "house") {
                NavigationStack {
                    ChannelsView(workspace: workspace, removeProblem: removeProblem, onRemoveFromDevice: onRemoveFromDevice)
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
