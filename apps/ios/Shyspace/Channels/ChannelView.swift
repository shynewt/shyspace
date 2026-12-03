import ShyCore
import SwiftUI

/// One channel's latest messages and its message box.
struct ChannelView: View {
    let name: String
    @State private var model: ChannelModel
    @Environment(\.shyColors) private var colors

    init(workspace: ShyWorkspace, channelId: String, name: String) {
        self.name = name
        _model = State(initialValue: ChannelModel(workspace: workspace, channelId: channelId))
    }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 12) {
                ForEach(model.messages) { message in
                    MessageRow(message: message)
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
        .safeAreaInset(edge: .bottom) { composer }
        .navigationTitle(name)
        .navigationBarTitleDisplayMode(.inline)
        .task { await model.follow() }
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let problem = model.problem {
                Text(problem)
                    .font(.footnote)
                    .foregroundStyle(colors.dangerText)
            }
            HStack(alignment: .bottom) {
                TextField("Message #\(name)", text: $model.draft, axis: .vertical)
                    .lineLimit(1...5)
                Button {
                    Task { await model.send() }
                } label: {
                    Image(systemName: "arrow.up.circle.fill").font(.title2)
                }
                .accessibilityLabel("Send")
                .disabled(model.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding()
        .background(.bar)
    }
}

private struct MessageRow: View {
    let message: ChannelModel.ShownMessage
    @Environment(\.shyColors) private var colors

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: .firstTextBaseline) {
                Text(message.authorName).font(.subheadline.weight(.semibold))
                Text(Date(timeIntervalSince1970: Double(message.createdMs) / 1000), format: .dateTime.hour().minute())
                    .font(.caption)
                    .foregroundStyle(colors.textFaint)
            }
            Text(message.text)
                .foregroundStyle(colors.text)
                .textSelection(.enabled)
        }
        .accessibilityElement(children: .combine)
    }
}
