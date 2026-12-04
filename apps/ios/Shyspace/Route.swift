import ShyCore

/// Where the app can go from its first screen.
enum Route: Hashable {
    /// `resuming` is a link a restart interrupted.
    case link(resuming: CheckAfterRestart?)
    case workspace(id: String)
    case channel(workspaceId: String, channelId: String, title: String)
    case thread(workspaceId: String, channelId: String, rootId: String, channelTitle: String)
    case devices(workspaceId: String)
    case activity(workspaceId: String)
}
