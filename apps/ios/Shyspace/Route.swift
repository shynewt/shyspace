import ShyCore

/// Where the app can go from its first screen or a tab.
enum Route: Hashable {
    /// `resuming` is a link a restart interrupted.
    case link(resuming: CheckAfterRestart?)
    case channel(workspaceId: String, channelId: String, title: String)
    case thread(workspaceId: String, channelId: String, rootId: String, channelTitle: String)
    case devices(workspaceId: String)
}
