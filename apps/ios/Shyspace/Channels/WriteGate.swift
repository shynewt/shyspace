import ShyCore
import SwiftUI

/// Whether you can still write in a channel, and if not, why; as the desktop decides.
nonisolated enum WriteGate: Equatable {
    case open
    /// You left or were removed; what was said while you were in it stays readable.
    case notAMember
    /// A direct message whose others all left the workspace.
    case othersLeft
    /// The owner started a new key this device didn't get. You can still write.
    case missingKey

    /// Whether the message box shows.
    var canWrite: Bool {
        self == .open || self == .missingKey
    }
}

/// The gate for `channel`; one the core no longer lists stays open, as on the desktop.
nonisolated func writeGate(_ channel: Channel?, members: [Member]) -> WriteGate {
    guard let channel else { return .open }
    guard channel.isMember else { return .notAMember }
    if channel.kind == .dm {
        let others = members.filter { channel.dmMembers.contains($0.id) }
        if !others.isEmpty && !others.contains(where: \.active) { return .othersLeft }
    }
    return channel.isMissingKey ? .missingKey : .open
}

/// Why the gate is closed, or why new messages can't be read; nil when it's simply open.
func writeGateNotice(_ gate: WriteGate, title: String) -> String? {
    switch gate {
    case .open:
        return nil
    case .notAMember:
        return "You're no longer in this channel. You can still read what was said while you were in it."
    case .othersLeft:
        return "\(title) left the workspace, so this conversation is read-only."
    case .missingKey:
        return "You can't read new messages here: the owner started a new key and your device didn't get it. Ask them to remove you and add you again."
    }
}

extension ShyWorkspace {
    func writeGate(of channelId: String) async throws -> WriteGate {
        let channel = try await channels().first { $0.id == channelId }
        let people = try await members()
        return Shyspace.writeGate(channel, members: people)
    }
}

/// The message box where you can still write, under the gate's notice when there is one.
struct GatedComposer<Box: View>: View {
    let gate: WriteGate
    let title: String
    @ViewBuilder let composer: () -> Box
    @Environment(\.shyColors) private var colors

    var body: some View {
        VStack(spacing: 0) {
            if let notice = writeGateNotice(gate, title: title) {
                Text(notice)
                    .font(.footnote)
                    .foregroundStyle(colors.textMuted)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12)
                    .background(colors.surface2, in: RoundedRectangle(cornerRadius: 8))
                    .padding(.horizontal)
                    .padding(.vertical, 8)
            }
            if gate.canWrite { composer() }
        }
        .background(.bar)
    }
}
