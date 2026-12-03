import ShyCore
import SwiftUI

/// The workspaces on this iPhone, once the core has opened them.
struct WorkspacesView: View {
    let model: AppModel

    var body: some View {
        NavigationStack {
            content.navigationTitle("shyspace")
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
                    Text(workspace.name)
                }
                ForEach(failures, id: \.workspaceId) { failure in
                    Label(failure.reason, systemImage: "exclamationmark.triangle")
                }
            }
        }
    }
}
