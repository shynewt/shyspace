import ShyCore
import SwiftUI

/// The app's first screen: the welcome until a workspace is on this iPhone, then its tabs.
struct WorkspacesView: View {
    let model: AppModel
    @State private var path: [Route] = []
    /// The workspace that couldn't open whose removal waits for a confirm.
    @State private var removing: Removable?
    @Environment(\.shyColors) private var colors

    var body: some View {
        root.task {
            await model.start()
            if let interrupted = model.takeInterruptedLink() { path = [.link(resuming: interrupted)] }
        }
    }

    @ViewBuilder private var root: some View {
        if let workspace = model.shownWorkspace {
            MainTabs(workspace: workspace, removeProblem: model.removeProblem, destination: destination) {
                Task { await model.removeFromDevice(workspace.workspaceId()) }
            }
                .id("\(workspace.workspaceId())-\(model.generation)")
        } else {
            NavigationStack(path: $path) {
                content
                    .navigationTitle("shyspace")
                    .navigationDestination(for: Route.self, destination: destination)
            }
        }
    }

    /// Before a workspace shows: starting, the welcome, or why the workspace didn't open.
    @ViewBuilder private var content: some View {
        switch model.state {
        case .starting:
            ProgressView()
        case .failed(let reason):
            ContentUnavailableView("shyspace couldn't start", systemImage: "exclamationmark.triangle", description: Text(reason))
        case .ready(let workspaces, let failures) where workspaces.isEmpty && failures.isEmpty:
            WelcomeView(problem: model.linkProblem) { path.append(.link(resuming: nil)) }
        case .ready(_, let failures) where failures.isEmpty && model.linkProblem == nil:
            notOpen
        case .ready(let workspaces, let failures):
            List {
                Section("Couldn't open your workspaces") {
                    ForEach(failures, id: \.workspaceId) { failure in
                        Label(failure.reason, systemImage: "exclamationmark.triangle")
                            .foregroundStyle(colors.dangerText)
                    }
                    if let linkProblem = model.linkProblem {
                        Label(linkProblem, systemImage: "exclamationmark.triangle")
                            .foregroundStyle(colors.dangerText)
                    }
                }
                Section {
                    ForEach(failures, id: \.workspaceId) { failure in
                        let workspace = Removable(id: failure.workspaceId, name: workspaces.first { $0.workspaceId == failure.workspaceId }?.name ?? failure.workspaceId)
                        Button(removeLabel(name: workspace.name, amongFailed: failures.count), role: .destructive) {
                            removing = workspace
                        }
                    }
                } footer: {
                    if let removeProblem = model.removeProblem {
                        Text(removeProblem).foregroundStyle(colors.dangerText)
                    }
                }
            }
            .scrollContentBackground(.hidden)
            .background(colors.bg)
            .confirmationDialog(
                "Remove \(removing?.name ?? "") from this device?",
                isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
                titleVisibility: .visible,
                presenting: removing
            ) { workspace in
                Button("Remove", role: .destructive) {
                    Task { await model.removeFromDevice(workspace.id) }
                }
            } message: { _ in
                Text(removeFromDeviceDetail)
            }
        }
    }

    @ViewBuilder private func destination(_ route: Route) -> some View {
        switch route {
        case .link(let resuming):
            if let linking = model.linking {
                LinkView(linking: linking, resuming: resuming) { workspaceId in
                    Task {
                        await model.linked(workspaceId: workspaceId)
                        path = []
                    }
                } onStopped: { outcome in
                    Task { await model.linkStopped(outcome) }
                }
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

/// A workspace on this iPhone that couldn't open.
struct Removable: Identifiable {
    let id: String
    let name: String
}

/// What removing a workspace from this iPhone does, for its confirm.
let removeFromDeviceDetail = "Its messages, pages and files are deleted from this device only. Everyone else keeps it, and you can join it again with a new invite. If you're its admin, you'll need your recovery kit to get the admin role back."

/// The button's words: the workspace is named only when several couldn't open.
func removeLabel(name: String, amongFailed count: Int) -> String {
    count == 1 ? "Remove from this device" : "Remove \(name) from this device"
}
