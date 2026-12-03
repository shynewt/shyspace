import Foundation
import Observation
import ShyCore

/// Your devices in one workspace, kept current while the screen shows them, and asking to
/// remove one.
@Observable
final class DevicesModel {
    /// This iPhone first, then your other devices, each saying whether it may be removed from here.
    private(set) var devices: [DeviceInfo] = []
    /// Linked but not yet added: it isn't one of your devices yet, so there's no list.
    private(set) var isReadingOnly = false
    private(set) var isLoading = true
    private(set) var problem: String?
    @ObservationIgnored private let workspace: ShyWorkspace

    init(workspace: ShyWorkspace) {
        self.workspace = workspace
    }

    /// Loads the devices, then reloads them on every change that touches them, until the
    /// calling task ends.
    func follow() async {
        let changes = workspace.changes()
        await reload()
        for await change in changes {
            switch change {
            case .members, .sync:
                await reload()
            default:
                continue
            }
        }
    }

    /// Asks the admin's app to remove the device `id`; the list shows it as removing once asked.
    func remove(_ id: String) async {
        await ask { try await self.workspace.removeMyDevice(id: id) }
    }

    /// Asks to remove the device `id` and the devices it linked that are still yours.
    func removeWithItsLinks(_ id: String) async {
        await ask { try await self.workspace.removeMyDeviceAndItsLinks(id: id) }
    }

    private func ask(_ removal: () async throws -> Void) async {
        problem = nil
        do {
            try await removal()
        } catch {
            problem = reason(of: error)
        }
    }

    private func reload() async {
        defer { isLoading = false }
        isReadingOnly = workspace.isReadingOnly()
        guard !isReadingOnly else {
            devices = []
            return
        }
        do {
            devices = try await workspace.myDevices()
        } catch {
            problem = reason(of: error)
        }
    }
}
