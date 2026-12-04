import ShyCore
import SwiftUI

/// The workspaces on this iPhone, once the core has opened them.
struct WorkspacesView: View {
    let model: AppModel
    @State private var path: [Route] = []
    @Environment(\.shyColors) private var colors

    var body: some View {
        NavigationStack(path: $path) {
            content
                .navigationTitle("shyspace")
                .navigationDestination(for: Route.self, destination: destination)
        }
        .task {
            await model.start()
            if let interrupted = model.takeInterruptedLink() { path = [.link(resuming: interrupted)] }
        }
    }

    @ViewBuilder private var content: some View {
        switch model.state {
        case .starting:
            ProgressView()
        case .failed(let reason):
            ContentUnavailableView("shyspace couldn't start", systemImage: "exclamationmark.triangle", description: Text(reason))
        case .ready(let workspaces, let failures) where workspaces.isEmpty && failures.isEmpty:
            WelcomeView(problem: model.linkProblem) { path.append(.link(resuming: nil)) }
        case .ready(let workspaces, let failures):
            List {
                ForEach(workspaces, id: \.workspaceId) { workspace in
                    NavigationLink(workspace.name, value: Route.workspace(id: workspace.workspaceId))
                }
                ForEach(failures, id: \.workspaceId) { failure in
                    Label(failure.reason, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(colors.dangerText)
                }
                if let linkProblem = model.linkProblem {
                    Label(linkProblem, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(colors.dangerText)
                }
            }
            .scrollContentBackground(.hidden)
            .background(colors.bg)
        }
    }

    @ViewBuilder private func destination(_ route: Route) -> some View {
        switch route {
        case .link(let resuming):
            if let linking = model.linking {
                LinkView(linking: linking, resuming: resuming) { workspaceId in
                    Task {
                        await model.linked(workspaceId: workspaceId)
                        path = [.workspace(id: workspaceId)]
                    }
                } onStopped: { outcome in
                    Task { await model.linkStopped(outcome) }
                }
            } else {
                notOpen
            }
        case .workspace(let id):
            if let workspace = model.workspace(id: id) {
                ChannelsView(workspace: workspace).id(model.generation)
            } else {
                notOpen
            }
        case .channel(let workspaceId, let channelId, let title):
            if let workspace = model.workspace(id: workspaceId) {
                ChannelView(workspace: workspace, channelId: channelId, title: title).id(model.generation)
            } else {
                notOpen
            }
        case .thread(let workspaceId, let channelId, let rootId, let channelTitle):
            if let workspace = model.workspace(id: workspaceId) {
                ThreadView(workspace: workspace, channelId: channelId, rootId: rootId, channelTitle: channelTitle).id(model.generation)
            } else {
                notOpen
            }
        case .activity(let workspaceId):
            if let workspace = model.workspace(id: workspaceId) {
                ActivityView(workspace: workspace).id(model.generation)
            } else {
                notOpen
            }
        case .devices(let workspaceId):
            if let workspace = model.workspace(id: workspaceId) {
                DevicesView(workspace: workspace).id(model.generation)
            } else {
                notOpen
            }
        }
    }

    private var notOpen: some View {
        ContentUnavailableView("This workspace isn't open", systemImage: "exclamationmark.triangle")
    }
}
