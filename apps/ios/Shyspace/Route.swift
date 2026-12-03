/// Where the app can go from its first screen.
enum Route: Hashable {
    case link
    case workspace(id: String)
    case channel(workspaceId: String, channelId: String, name: String)
}
