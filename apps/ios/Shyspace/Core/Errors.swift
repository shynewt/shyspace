import Foundation
import ShyCore

/// What went wrong, in the core's words where it gave them.
nonisolated func reason(of error: any Error) -> String {
    switch error {
    case ShyError.Failed(let reason), DeviceKeyStoreError.Failed(let reason):
        reason
    default:
        error.localizedDescription
    }
}
