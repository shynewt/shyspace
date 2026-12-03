import ShyCore

/// What a workspace's list shows: the channels you're in, then your notes and direct messages.
struct ChannelList: Equatable {
    var channels: [Channel] = []
    /// As on the desktop, your notes lead the direct messages.
    var direct: [Channel] = []

    init() {}

    init(from all: [Channel]) {
        let joined = all.filter(\.isMember)
        channels = joined.filter { $0.kind == .public || $0.kind == .private }
        direct = joined.filter { $0.kind == .notes } + joined.filter { $0.kind == .dm }
    }
}

/// The name a channel shows with: `#name`, Notes, or for a direct message, the others' names.
func channelTitle(_ channel: Channel, members: [Member]) -> String {
    switch channel.kind {
    case .notes:
        return "Notes"
    case .dm:
        let names = channel.dmMembers.map { id in displayName(members.first { $0.id == id }?.name ?? "", id: id) }
        // Everyone else may have left; the row still needs a name.
        return names.isEmpty ? "Direct message" : names.joined(separator: ", ")
    case .public, .private:
        return "#\(channel.name)"
    }
}

/// A member's name, or a short stand-in while it's blank.
func displayName(_ name: String, id: String) -> String {
    let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? "member \(id.prefix(6))" : trimmed
}
