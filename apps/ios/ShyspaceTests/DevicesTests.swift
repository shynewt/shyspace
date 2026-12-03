import Foundation
import ShyCore
import Testing
@testable import Shyspace

struct DeviceNamesTests {
    private let thirdOfDecember: Int64 = 1_764_763_200_000

    @Test func eachDeviceIsNamedForWhatItIsAndWhenItWasLinked() {
        #expect(deviceName(.testDevice("phone", isThisDevice: true)) == "This iPhone")
        #expect(deviceName(.testDevice("laptop", linkedMs: nil)) == "Mac, your first device")
        #expect(deviceName(.testDevice("pixel", platform: .android, linkedMs: thirdOfDecember)).hasPrefix("Android, linked "))
        #expect(deviceName(.testDevice("unknown", platform: nil, linkedMs: nil)) == "Device, your first device")
    }

    @Test func eachDeviceSaysHowItStands() {
        #expect(deviceState(.testDevice("phone", isThisDevice: true)) == "Active now")
        #expect(deviceState(.testDevice("new", isLinking: true)).hasPrefix("Linking…"))
        #expect(deviceState(.testDevice("old", isRemoving: true)).hasPrefix("Removing…"))
        #expect(deviceState(.testDevice("quiet")) == "No activity seen yet")
        let now = Date(timeIntervalSince1970: TimeInterval(thirdOfDecember) / 1000 + 3600)
        #expect(deviceState(.testDevice("used", lastActiveMs: thirdOfDecember), now: now) == "Last active 1 hour ago")
    }
}

struct DevicesModelTests {
    @Test func yourOnlyDeviceIsListedAndARemovalTheCoreRefusesSaysWhy() async throws {
        let core = TestCore()
        let acme = try await core.createAcme()
        let model = DevicesModel(workspace: acme)
        let following = Task { await model.follow() }
        try await eventually("the devices to load") { !model.isLoading }
        let only = try #require(model.devices.first)

        #expect(model.devices.count == 1)
        #expect(only.isThisDevice)
        #expect(!only.mayRemove)
        #expect(!model.isReadingOnly)

        await model.remove(only.id)
        #expect(model.problem == only.whyNotRemovable)

        await model.removeWithItsLinks(only.id)
        #expect(model.problem != nil)
        #expect(model.devices.map(\.id) == [only.id])
        following.cancel()
        try await core.close()
    }
}

extension DeviceInfo {
    /// A device as `myDevices` lists it, removable unless the test says otherwise.
    static func testDevice(
        _ id: String,
        isThisDevice: Bool = false,
        platform: Platform? = .macOs,
        linkedMs: Int64? = 1_764_720_000_000,
        lastActiveMs: Int64? = nil,
        isRemoving: Bool = false,
        isLinking: Bool = false
    ) -> DeviceInfo {
        DeviceInfo(
            id: id, isThisDevice: isThisDevice, isFirstDevice: linkedMs == nil, platform: platform,
            linkedMs: linkedMs, isActiveNow: isThisDevice, lastActiveMs: lastActiveMs, hasNoActivitySeen: false,
            isRemoving: isRemoving, isLinking: isLinking, linkedDevices: [], mayRemove: !isThisDevice,
            whyNotRemovable: nil
        )
    }
}
