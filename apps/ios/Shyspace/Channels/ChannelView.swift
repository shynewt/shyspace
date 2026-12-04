import ShyCore
import SwiftUI

/// One channel's latest messages and its message box.
struct ChannelView: View {
    let title: String
    @State private var model: ChannelModel
    /// The messages on screen now, so the channel is read only once its newest one shows.
    @State private var visibleMessages: Set<String> = []
    @State private var isShowingMembers = false
    private let workspaceId: String
    private let channelId: String
    @Environment(\.shyColors) private var colors
    @Environment(\.scenePhase) private var scenePhase

    init(workspace: ShyWorkspace, channelId: String, title: String) {
        self.title = title
        self.workspaceId = workspace.workspaceId()
        self.channelId = channelId
        _model = State(initialValue: ChannelModel(workspace: workspace, channelId: channelId))
    }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 12) {
                ForEach(model.messages) { message in
                    MessageRow(message: message, box: model.box, thread: .thread(workspaceId: workspaceId, channelId: channelId, rootId: message.id, channelTitle: title))
                        .onScrollVisibilityChange { isVisible in
                            if isVisible { visibleMessages.insert(message.id) } else { visibleMessages.remove(message.id) }
                        }
                }
            }
            .padding()
        }
        .defaultScrollAnchor(.bottom)
        .defaultScrollAnchor(.bottom, for: .sizeChanges)
        .background(colors.bg)
        .overlay {
            if model.isLoading {
                ProgressView()
            } else if model.messages.isEmpty && model.problem == nil {
                ContentUnavailableView("No messages yet", systemImage: "bubble.left")
            }
        }
        .safeAreaInset(edge: .bottom) {
            GatedComposer(gate: model.writeGate, title: title) {
                Composer(placeholder: "Message \(title)", box: model.box, screenProblem: model.problem)
            }
        }
        .navigationTitle(title)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if model.channelMembers != nil {
                Button("Members", systemImage: "person.2") { isShowingMembers = true }
            }
        }
        .sheet(isPresented: $isShowingMembers) {
            if let channelMembers = model.channelMembers {
                PrivateMembersView(title: title, channel: channelMembers)
                    .presentationDetents([.medium, .large])
            }
        }
        .task { await model.follow() }
        .task(id: newestSeen) {
            if let newestSeen { await model.markSeen(newestSeen) }
        }
    }

    /// The newest message, once it's on screen with the app in front: not while scrolled up
    /// reading older ones, nor left open behind another app.
    private var newestSeen: String? {
        guard scenePhase == .active, let newest = model.messages.last?.id, visibleMessages.contains(newest) else { return nil }
        return newest
    }
}
