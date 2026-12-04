import ShyCore
import SwiftUI

/// One thread: its first message, the replies under it, and a reply box.
struct ThreadView: View {
    let channelTitle: String
    @State private var model: ThreadModel
    /// The replies on screen now, so the thread is read only once its newest one shows.
    @State private var visibleReplies: Set<String> = []
    @Environment(\.shyColors) private var colors
    @Environment(\.scenePhase) private var scenePhase

    init(workspace: ShyWorkspace, channelId: String, rootId: String, channelTitle: String) {
        self.channelTitle = channelTitle
        _model = State(initialValue: ThreadModel(workspace: workspace, channelId: channelId, rootId: rootId))
    }

    var body: some View {
        content
            .background(colors.bg)
            .navigationTitle("Thread")
            .navigationSubtitle("in \(channelTitle)")
            .navigationBarTitleDisplayMode(.inline)
            .task { await model.follow() }
            .task(id: newestSeen) {
                if let newestSeen { await model.markSeen(newestSeen) }
            }
    }

    @ViewBuilder private var content: some View {
        if model.isGone {
            ContentUnavailableView("This thread was deleted.", systemImage: "bubble.left.and.bubble.right")
        } else if let root = model.root {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    MessageRow(message: root, box: model.box)
                    if !model.replies.isEmpty {
                        Text(model.replies.count == 1 ? "1 reply" : "\(model.replies.count) replies")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(colors.textMuted)
                    }
                    ForEach(model.replies) { reply in
                        MessageRow(message: reply, box: model.box)
                            .onScrollVisibilityChange { isVisible in
                                if isVisible { visibleReplies.insert(reply.id) } else { visibleReplies.remove(reply.id) }
                            }
                    }
                }
                .padding()
            }
            .defaultScrollAnchor(.bottom)
            .defaultScrollAnchor(.bottom, for: .sizeChanges)
            .safeAreaInset(edge: .bottom) {
                GatedComposer(gate: model.writeGate, title: channelTitle) {
                    Composer(placeholder: "Reply…", box: model.box, screenProblem: model.problem)
                }
            }
        } else if model.isLoading {
            ProgressView()
        } else if let problem = model.problem {
            ContentUnavailableView("The thread couldn't load", systemImage: "exclamationmark.triangle", description: Text(problem))
        }
    }

    /// The newest reply, once it's on screen with the app in front.
    private var newestSeen: String? {
        guard scenePhase == .active, let newest = model.replies.last?.id, visibleReplies.contains(newest) else { return nil }
        return newest
    }
}
