import Foundation
import ShyCore
import SwiftUI

/// A private channel's people, as its members sheet shows them.
nonisolated struct ChannelMembers: Equatable {
    let members: PrivateMembers
    /// Everyone in the workspace, for names.
    let people: [Member]
    /// Your devices, when another of them manages the channel.
    let devices: [DeviceInfo]
}

extension ShyWorkspace {
    /// Who's in `channel`, for a private channel you're in; nil otherwise.
    func channelMembers(_ channel: Channel?, people: [Member]) async throws -> ChannelMembers? {
        guard let channel, channel.kind == .private, channel.isMember else { return nil }
        let members = try await privateMembers(channel: channel.id)
        guard case .elsewhere = members.management else { return ChannelMembers(members: members, people: people, devices: []) }
        return ChannelMembers(members: members, people: people, devices: try await myDevices())
    }
}

/// Why this device can't change who's in a channel you own, and where that's done; nil when it can.
func managementLine(_ management: Management, devices: [DeviceInfo], now: Date = .now) -> String? {
    switch management {
    case .here:
        return nil
    case .removed:
        return "This device was removed from the workspace, so it can't change who's in this channel."
    case .awaitingSecrets:
        return "This device is still getting your private channels from your other devices, so it can't change who's in this one yet."
    case .beingRemoved:
        return "This device is being removed, so it can't change who's in this channel."
    case .deviceRemoved:
        return "Managed from a device that was removed, so nobody can add or remove people here any more. To do that, start a new channel."
    case .elsewhere(let id):
        let device = devices.first { $0.id == id }
        let name = managingDeviceName(device)
        guard let device, !device.isActiveNow, !device.hasNoActivitySeen, let lastActiveMs = device.lastActiveMs else {
            return "Managed from \(name)."
        }
        let formatter = RelativeDateTimeFormatter()
        formatter.dateTimeStyle = .named
        let lastActive = formatter.localizedString(for: Date(timeIntervalSince1970: TimeInterval(lastActiveMs) / 1000), relativeTo: now)
        return "Managed from \(name), last active \(lastActive)."
    }
}

/// How to leave a channel you own while another of your devices manages it; nil otherwise. A
/// phone has no Make owner, so it says nothing when it manages the channel itself.
func leaveHint(_ members: PrivateMembers, devices: [DeviceInfo]) -> String? {
    guard case .elsewhere(let id) = members.management, members.members.count > 1 else { return nil }
    return "To leave, make someone else the owner from \(managingDeviceName(devices.first { $0.id == id })) first."
}

/// "your laptop" or "your phone"; "your other device" when the platform, or the device, isn't known here yet.
func managingDeviceName(_ device: DeviceInfo?) -> String {
    switch device?.platform {
    case nil: "your other device"
    case .android, .ios: "your phone"
    case .macOs, .linux, .windows: "your laptop"
    }
}

/// Who's in a private channel, the owner and the invited marked, and when you own it but this
/// iPhone can't change who's in it, why and where that's done. The phone manages no channel.
struct PrivateMembersView: View {
    let title: String
    let channel: ChannelMembers
    @Environment(\.shyColors) private var colors

    var body: some View {
        NavigationStack {
            List {
                Section {
                    ForEach(channel.members.members, id: \.self) { id in
                        row(id)
                    }
                } footer: {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(notes, id: \.self) { Text($0) }
                    }
                }
            }
            .scrollContentBackground(.hidden)
            .background(colors.bg)
            .navigationTitle("People in \(title)")
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    private var notes: [String] {
        let members = channel.members
        return [
            members.invited.isEmpty ? nil : "Invited people haven't read anything here yet, so they may not have its key.",
            members.management.flatMap { managementLine($0, devices: channel.devices) },
            leaveHint(members, devices: channel.devices),
        ].compactMap { $0 }
    }

    private func row(_ id: String) -> some View {
        let person = channel.people.first { $0.id == id }
        return HStack {
            Text(displayName(person?.name ?? "", id: id)).foregroundStyle(colors.text)
            Spacer()
            if id == channel.members.owner { badge("Owner") }
            if channel.members.invited.contains(id) { badge("Invited") }
        }
        .accessibilityElement(children: .combine)
    }

    private func badge(_ text: String) -> some View {
        Text(text)
            .font(.caption.weight(.semibold))
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(TintShapeStyle.tint.opacity(0.15), in: Capsule())
            .foregroundStyle(.tint)
    }
}
