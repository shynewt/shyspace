import ShyCore
import SwiftUI

/// The workspaces on this iPhone, once the core has opened them.
struct WorkspacesView: View {
    let model: AppModel
    @Environment(\.shyColors) private var colors

    var body: some View {
        NavigationStack {
            content
                .navigationTitle("shyspace")
                .navigationDestination(for: Route.self, destination: destination)
        }
        .task { await model.start() }
    }

    @ViewBuilder private var content: some View {
        switch model.state {
        case .starting:
            ProgressView()
        case .failed(let reason):
            ContentUnavailableView("shyspace couldn't start", systemImage: "exclamationmark.triangle", description: Text(reason))
        case .ready(let workspaces, let failures) where workspaces.isEmpty && failures.isEmpty:
            ContentUnavailableView("No workspace on this iPhone yet", systemImage: "bubble.left.and.bubble.right")
        case .ready(let workspaces, let failures):
            List {
                ForEach(workspaces, id: \.workspaceId) { workspace in
                    NavigationLink(workspace.name, value: Route.workspace(id: workspace.workspaceId))
                }
                ForEach(failures, id: \.workspaceId) { failure in
                    Label(failure.reason, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(colors.dangerText)
                }
            }
            .scrollContentBackground(.hidden)
            .background(colors.bg)
        }
    }

    @ViewBuilder private func destination(_ route: Route) -> some View {
        switch route {
        case .workspace(let id):
            if let workspace = model.workspace(id: id) {
                ChannelsView(workspace: workspace)
            } else {
                notOpen
            }
        case .channel(let workspaceId, let channelId, let name):
            if let workspace = model.workspace(id: workspaceId) {
                ChannelView(workspace: workspace, channelId: channelId, name: name)
            } else {
                notOpen
            }
        }
    }

    private var notOpen: some View {
        ContentUnavailableView("This workspace isn't open", systemImage: "exclamationmark.triangle")
    }
}
