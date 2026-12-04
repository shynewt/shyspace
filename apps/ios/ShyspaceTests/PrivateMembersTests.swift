import Foundation
import ShyCore
import Testing
@testable import Shyspace

struct PrivateMembersTests {
    private let thirdOfDecember: Int64 = 1_764_763_200_000

    private func owned(_ management: Management, members: [String] = ["ada", "grace"]) -> PrivateMembers {
        PrivateMembers(members: members, invited: [], owner: "ada", isOwner: true, management: management)
    }

    @Test func managedHereNeedsNoLineAndNoLeaveHint() {
        #expect(managementLine(.here, devices: []) == nil)
        #expect(leaveHint(owned(.here), devices: []) == nil)
    }

    @Test func anotherDeviceManagingItIsNamedWithWhenItWasLastActive() {
        let laptop = DeviceInfo.testDevice("laptop", platform: .linux, lastActiveMs: thirdOfDecember)
        let now = Date(timeIntervalSince1970: TimeInterval(thirdOfDecember) / 1000 + 3600)

        #expect(managementLine(.elsewhere(device: "laptop"), devices: [laptop], now: now) == "Managed from your laptop, last active 1 hour ago.")
        #expect(leaveHint(owned(.elsewhere(device: "laptop")), devices: [laptop]) == "To leave, make someone else the owner from your laptop first.")
    }

    @Test func aManagingDeviceActiveNowSeenNeverOrNotKnownHereIsNamedWithoutATime() {
        var phone = DeviceInfo.testDevice("phone", platform: .android, lastActiveMs: thirdOfDecember)
        phone.isActiveNow = true
        #expect(managementLine(.elsewhere(device: "phone"), devices: [phone]) == "Managed from your phone.")
        #expect(managementLine(.elsewhere(device: "laptop"), devices: [.testDevice("laptop")]) == "Managed from your laptop.")
        #expect(managementLine(.elsewhere(device: "gone"), devices: []) == "Managed from your other device.")
        #expect(managementLine(.elsewhere(device: "old"), devices: [.testDevice("old", platform: nil)]) == "Managed from your other device.")
    }

    @Test func everyOtherStateSaysWhyThisDeviceCantChangeWhoIsIn() {
        #expect(managementLine(.awaitingSecrets, devices: []) == "This device is still getting your private channels from your other devices, so it can't change who's in this one yet.")
        #expect(managementLine(.beingRemoved, devices: []) == "This device is being removed, so it can't change who's in this channel.")
        #expect(managementLine(.deviceRemoved, devices: []) == "Managed from a device that was removed, so nobody can add or remove people here any more. To do that, start a new channel.")
        #expect(managementLine(.removed, devices: []) == "This device was removed from the workspace, so it can't change who's in this channel.")
    }

    @Test func theLeaveHintShowsOnlyWhenAnotherDeviceManagesItAndYouAreNotAlone() {
        #expect(leaveHint(owned(.deviceRemoved), devices: []) == nil)
        #expect(leaveHint(owned(.awaitingSecrets), devices: []) == nil)
        #expect(leaveHint(owned(.elsewhere(device: "laptop"), members: ["ada"]), devices: []) == nil)
    }
}
