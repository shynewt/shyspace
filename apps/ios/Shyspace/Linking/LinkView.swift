import ShyCore
import SwiftUI

/// Linking this iPhone with the code from the person's computer, step by step.
struct LinkView: View {
    @State private var model: LinkModel
    /// The code as typed: kept in memory only, never in saved state.
    @State private var typed = ""
    @State private var way = CodeScanner.isSupported ? CodeWay.scan : CodeWay.paste
    @State private var cameraAccess = CameraAccess.current
    @State private var isCameraUnavailable = false
    /// Goes up with each link code the camera hands on, for the haptic.
    @State private var codesScanned = 0
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.openURL) private var openURL
    private let onReading: (String) -> Void
    private let onStopped: (StopOutcome) -> Void
    @Environment(\.shyColors) private var colors

    init(
        linking: any PhoneLinking,
        resuming: CheckAfterRestart?,
        onReading: @escaping (String) -> Void,
        onStopped: @escaping (StopOutcome) -> Void
    ) {
        _model = State(initialValue: LinkModel(linking: linking, resuming: resuming))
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
            await model.resume()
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
        .onChange(of: scenePhase) { _, phase in
            // Camera access may have changed in Settings meanwhile, or a busy camera freed up.
            guard phase == .active else { return }
            cameraAccess = CameraAccess.current
            isCameraUnavailable = false
        }
        .sensoryFeedback(.success, trigger: codesScanned)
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
            Text("This iPhone will see your workspace's history and channels. Private channels and DMs arrive once your workspace adds this phone.")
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
        switch way {
        case .scan:
            Text("Scan the code on your computer").font(.title2.bold())
            whereTheCodeIs
            scanner
            Button("Paste the code instead") { way = .paste }
        case .paste:
            Text("Paste the code from your computer").font(.title2.bold())
            whereTheCodeIs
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
            if CodeScanner.isSupported {
                Button("Scan the code instead") { way = .scan }
            }
        }
        if let problem {
            Text(problem).foregroundStyle(colors.dangerText)
        }
    }

    private var whereTheCodeIs: some View {
        Text("In shyspace on your computer: **your name** (bottom left) › **Settings** › **Devices** › **Link a device**. If the sidebar is hidden, show it first.")
            .accessibilityLabel("In shyspace on your computer, click your name at the bottom left, then Settings, Devices, and Link a device. If the sidebar is hidden, show it first.")
    }

    /// The camera, once it may be used; asked for here, when the person chose to link.
    @ViewBuilder private var scanner: some View {
        switch cameraAccess {
        case .granted where isCameraUnavailable:
            Text("The camera is busy or unavailable.").foregroundStyle(colors.textMuted)
        case .granted:
            CodeScanner(isLinkCode: model.isWholeCode) { code in
                if model.isWholeCode(code) { codesScanned += 1 }
                Task { await model.codeSubmitted(code) }
            } onUnavailable: {
                isCameraUnavailable = true
            }
            .aspectRatio(1, contentMode: .fit)
            .clipShape(RoundedRectangle(cornerRadius: 16))
            .accessibilityElement()
            .accessibilityLabel("Camera. Hold the code inside the frame.")
        case .notAsked:
            ProgressView()
                .frame(maxWidth: .infinity)
                .task { cameraAccess = await CameraAccess.ask() }
        case .refused:
            Text("Camera access is off.").foregroundStyle(colors.textMuted)
            Button("Allow in Settings") {
                if let settings = URL(string: UIApplication.openSettingsURLString) { openURL(settings) }
            }
        }
    }

    /// A six-digit number in two groups of three, easier to compare at a glance.
    private func spaced(_ number: String) -> String {
        guard number.count == 6 else { return number }
        return "\(number.prefix(3)) \(number.suffix(3))"
    }
}
