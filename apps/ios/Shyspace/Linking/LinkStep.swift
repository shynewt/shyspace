/// Where linking this iPhone to a person's account stands, as the new device sees it.
enum LinkStep: Equatable {
    /// Waiting for a link code; `problem` says, in the core's words, why the last one didn't work.
    case enterCode(problem: String?)
    /// The code is in, and the request is on its way to the other device and back.
    /// `isTakingLong` once that has taken a while: this iPhone may be offline, or the other
    /// device closed it.
    case connecting(isTakingLong: Bool)
    /// The other device must confirm by tapping this number among decoys.
    case checking(number: String)
    /// The link ended without this iPhone being added, for this reason (the core's words).
    case ended(reason: String)
    /// Linked for reading: the workspace opens, and this iPhone can send once it's added.
    case reading(workspaceId: String)
}

/// How the person hands in the code: with the camera, or by pasting or typing it.
enum CodeWay {
    case scan
    case paste
}
