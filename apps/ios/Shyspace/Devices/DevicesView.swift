import ShyCore
import SwiftUI

/// Your devices in this workspace, and asking to remove one.
struct DevicesView: View {
    @State private var model: DevicesModel
    @State private var confirmingId: String?
    @Environment(\.shyColors) private var colors

    init(workspace: ShyWorkspace) {
        _model = State(initialValue: DevicesModel(workspace: workspace))
    }

    var body: some View {
        List {
            Section {
                ForEach(model.devices, id: \.id) { device in
                    DeviceRow(device: device) { confirmingId = device.id }
                }
            } footer: {
                if let problem = model.problem {
                    Text(problem).foregroundStyle(colors.dangerText)
                }
            }
        }
        .scrollContentBackground(.hidden)
        .background(colors.bg)
        .safeAreaInset(edge: .top) {
            if !model.isLoading {
                Text(model.isReadingOnly
                    ? "Your devices appear here once this iPhone is added."
                    : "Each device has its own key. Remove one you lost, and it stops getting messages once your workspace confirms.")
                    .font(.subheadline)
                    .foregroundStyle(colors.textMuted)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal)
            }
        }
        .overlay {
            if model.isLoading { ProgressView() }
        }
        .navigationTitle("Your devices")
        .navigationBarTitleDisplayMode(.inline)
        .task { await model.follow() }
        .confirmationDialog(confirmTitle, isPresented: isConfirming, titleVisibility: .visible, presenting: confirming) { device in
            removeButtons(for: device)
        } message: { device in
            Text(confirmMessage(for: device))
        }
    }

    private var confirming: DeviceInfo? {
        model.devices.first { $0.id == confirmingId }
    }

    private var isConfirming: Binding<Bool> {
        Binding(get: { confirming != nil }, set: { if !$0 { confirmingId = nil } })
    }

    private var confirmTitle: String {
        guard let device = confirming else { return "" }
        return device.isThisDevice ? "Remove this iPhone?" : "Remove “\(deviceName(device))”?"
    }

    private func linked(to device: DeviceInfo) -> [DeviceInfo] {
        model.devices.filter { device.linkedDevices.contains($0.id) }
    }

    @ViewBuilder private func removeButtons(for device: DeviceInfo) -> some View {
        let hasLinked = !linked(to: device).isEmpty
        Button(hasLinked ? "Remove this one" : "Remove", role: .destructive) {
            Task { await model.remove(device.id) }
        }
        if hasLinked {
            Button("Also remove the devices it linked", role: .destructive) {
                Task { await model.removeWithItsLinks(device.id) }
            }
        }
        Button("Cancel", role: .cancel) {}
    }

    private func confirmMessage(for device: DeviceInfo) -> String {
        var lines = [device.isLinking
            ? "It isn't added yet. Removing it stops the link."
            : "Once your workspace confirms, it stops getting messages and can't send as you."]
        if device.hasNoActivitySeen { lines.append("It hasn't been seen yet.") }
        let names = linked(to: device).map(deviceName)
        if !names.isEmpty { lines.append("It linked: \(names.joined(separator: ", "))") }
        return lines.joined(separator: "\n\n")
    }
}

private struct DeviceRow: View {
    let device: DeviceInfo
    let onRemove: () -> Void
    @Environment(\.shyColors) private var colors

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: icon)
                .foregroundStyle(colors.textMuted)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(deviceName(device))
                Text(deviceState(device))
                    .font(.subheadline)
                    .foregroundStyle(colors.textMuted)
                if let why = shownReason {
                    Text(why)
                        .font(.footnote)
                        .foregroundStyle(colors.textMuted)
                }
            }
            .accessibilityElement(children: .combine)
            Spacer()
            if device.mayRemove {
                Button(action: onRemove) {
                    Image(systemName: "trash")
                }
                .buttonStyle(.borderless)
                .accessibilityLabel(device.isThisDevice ? "Remove this iPhone" : "Remove \(deviceName(device))")
            }
        }
    }

    /// This iPhone's own reason (your only device) is plain from the rest of the screen.
    private var shownReason: String? {
        guard !device.mayRemove, !device.isThisDevice, !device.isRemoving else { return nil }
        return device.whyNotRemovable
    }

    private var icon: String {
        switch device.platform {
        case nil: "desktopcomputer"
        case .android, .ios: "iphone"
        case .macOs, .linux, .windows: "laptopcomputer"
        }
    }
}
