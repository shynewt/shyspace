import ShyCore
import SwiftUI

/// Linking this iPhone with the code from the person's computer, step by step.
struct LinkView: View {
    @State private var model: LinkModel
    /// The code as typed: kept in memory only, never in saved state.
    @State private var typed = ""
    private let takeInterruptedLink: () -> CheckAfterRestart?
    private let onReading: (String) -> Void
    private let onStopped: (StopOutcome) -> Void
    @Environment(\.shyColors) private var colors

    init(
        linking: any PhoneLinking,
        takeInterruptedLink: @escaping () -> CheckAfterRestart?,
        onReading: @escaping (String) -> Void,
        onStopped: @escaping (StopOutcome) -> Void
    ) {
        _model = State(initialValue: LinkModel(linking: linking))
        self.takeInterruptedLink = takeInterruptedLink
        self.onReading = onReading
        self.onStopped = onStopped
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                content
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
        }
        .background(colors.bg)
        .navigationTitle("Link this iPhone")
        .navigationBarTitleDisplayMode(.inline)
        .task {
            if let interrupted = takeInterruptedLink() {
                await model.resume(from: interrupted)
            }
        }
        .onChange(of: model.step) { _, step in
            if case .enterCode = step {} else { typed = "" }
            if case .reading(let workspaceId) = step { onReading(workspaceId) }
        }
        .onDisappear {
            Task { [model, onStopped] in
                if let outcome = await model.stop() { onStopped(outcome) }
            }
        }
    }

    @ViewBuilder private var content: some View {
        switch model.step {
        case .enterCode(let problem):
            enterCode(problem: problem)
        case .connecting(let isTakingLong):
            ProgressView()
            Text("Connecting to your computer").font(.title2.bold())
            Text(isTakingLong
                ? "Taking a while. Check that this iPhone is online and Link a device is still open on your computer. Still trying…"
                : "This takes a few seconds.")
                .foregroundStyle(colors.textMuted)
        case .checking(let number):
            Text("On your computer, tap this number").font(.title2.bold())
            Text(spaced(number))
                .font(.system(size: 44, weight: .semibold, design: .monospaced))
                .accessibilityLabel(number.map(String.init).joined(separator: " "))
            Text("Waiting for your computer…").foregroundStyle(colors.textMuted)
            Text("This iPhone will see your workspace's history and channels. Private channels and direct messages come later.")
                .font(.footnote)
                .foregroundStyle(colors.textMuted)
        case .ended(let reason):
            Text("This iPhone wasn't linked").font(.title2.bold())
            Text(reason).foregroundStyle(colors.dangerText)
            Button("Start again") {
                typed = ""
                model.startAgain()
            }
            .buttonStyle(.borderedProminent)
        case .reading:
            ProgressView()
        }
    }

    @ViewBuilder private func enterCode(problem: String?) -> some View {
        Text("Paste the code from your computer").font(.title2.bold())
        Text("In shyspace on your computer: **your name** (bottom left) › **Settings** › **Devices** › **Link a device**. If the sidebar is hidden, show it first.")
            .accessibilityLabel("In shyspace on your computer, click your name at the bottom left, then Settings, Devices, and Link a device. If the sidebar is hidden, show it first.")
        PasteButton(payloadType: String.self) { pasted in
            guard let code = pasted.first else { return }
            Task { await model.codeSubmitted(code) }
        }
        TextField("Or type it here", text: $typed)
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .keyboardType(.asciiCapable)
            .privacySensitive()
            .textFieldStyle(.roundedBorder)
            .onChange(of: typed) { _, text in
                Task { await model.codeChanged(text) }
            }
            .onSubmit {
                Task { await model.codeSubmitted(typed) }
            }
        if let problem {
            Text(problem).foregroundStyle(colors.dangerText)
        }
    }

    /// A six-digit number in two groups of three, easier to compare at a glance.
    private func spaced(_ number: String) -> String {
        guard number.count == 6 else { return number }
        return "\(number.prefix(3)) \(number.suffix(3))"
    }
}
