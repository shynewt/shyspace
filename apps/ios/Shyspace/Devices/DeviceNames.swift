import Foundation
import ShyCore

/// A device as your own screens name it: "This iPhone", or "Mac, linked 3 Dec".
func deviceName(_ device: DeviceInfo) -> String {
    if device.isThisDevice { return "This iPhone" }
    let platform = platformName(device.platform)
    guard let linkedMs = device.linkedMs else { return "\(platform), your first device" }
    return "\(platform), linked \(date(ms: linkedMs).formatted(.dateTime.day().month(.abbreviated)))"
}

/// How a device stands, in one still line.
func deviceState(_ device: DeviceInfo, now: Date = .now) -> String {
    if device.isLinking { return "Linking… It can send once your workspace adds it." }
    if device.isRemoving { return "Removing… finishes when your workspace confirms. Until then it can still read and send." }
    if device.isThisDevice || device.isActiveNow { return "Active now" }
    guard !device.hasNoActivitySeen, let lastActiveMs = device.lastActiveMs else { return "No activity seen yet" }
    let formatter = RelativeDateTimeFormatter()
    formatter.dateTimeStyle = .named
    return "Last active \(formatter.localizedString(for: date(ms: lastActiveMs), relativeTo: now))"
}

/// What a device runs on, or "Device" where only the device that linked it knows.
func platformName(_ platform: Platform?) -> String {
    switch platform {
    case nil: "Device"
    case .android: "Android"
    case .ios: "iPhone"
    case .macOs: "Mac"
    case .linux: "Linux"
    case .windows: "Windows"
    }
}

private func date(ms: Int64) -> Date {
    Date(timeIntervalSince1970: TimeInterval(ms) / 1000)
}
