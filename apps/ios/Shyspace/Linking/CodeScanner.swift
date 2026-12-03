import AVFoundation
import SwiftUI
import VisionKit

/// The camera reading QR codes while it shows, on this iPhone: frames are read and dropped.
/// Each new code is handed on once in a row: a link code first if several are in view, but any
/// other too, so the core can say why it won't do (run out, or not a link code).
struct CodeScanner: UIViewControllerRepresentable {
    let isLinkCode: (String) -> Bool
    let onCode: (String) -> Void
    let onUnavailable: () -> Void

    /// Whether this iPhone can scan at all (the simulator can't).
    static var isSupported: Bool {
        DataScannerViewController.isSupported
    }

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])],
            // A link code makes a dense QR code.
            qualityLevel: .accurate,
            recognizesMultipleItems: true,
            isHighFrameRateTrackingEnabled: false,
            isPinchToZoomEnabled: true,
            isGuidanceEnabled: true,
            isHighlightingEnabled: true
        )
        scanner.delegate = context.coordinator
        return scanner
    }

    func updateUIViewController(_ scanner: DataScannerViewController, context: Context) {
        context.coordinator.parent = self
        guard !scanner.isScanning else { return }
        do {
            try scanner.startScanning()
        } catch {
            // Not while SwiftUI is updating views.
            Task { [onUnavailable] in onUnavailable() }
        }
    }

    static func dismantleUIViewController(_ scanner: DataScannerViewController, coordinator: Coordinator) {
        scanner.stopScanning()
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(parent: self)
    }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        var parent: CodeScanner
        private var codes = RepeatedCodes()

        init(parent: CodeScanner) {
            self.parent = parent
        }

        func dataScanner(_ dataScanner: DataScannerViewController, didAdd addedItems: [RecognizedItem], allItems: [RecognizedItem]) {
            handOn(allItems)
        }

        func dataScanner(_ dataScanner: DataScannerViewController, didUpdate updatedItems: [RecognizedItem], allItems: [RecognizedItem]) {
            handOn(allItems)
        }

        func dataScanner(_ dataScanner: DataScannerViewController, becameUnavailableWithError error: DataScannerViewController.ScanningUnavailable) {
            parent.onUnavailable()
        }

        private func handOn(_ items: [RecognizedItem]) {
            let texts = items.map { item -> String? in
                guard case .barcode(let barcode) = item else { return nil }
                return barcode.payloadStringValue
            }
            guard let code = codeToHandOn(texts, isLinkCode: parent.isLinkCode), codes.isNew(code) else { return }
            parent.onCode(code)
        }
    }
}

/// The text of the codes in view to hand on: a link code if there is one, otherwise the first with
/// text.
func codeToHandOn(_ texts: [String?], isLinkCode: (String) -> Bool) -> String? {
    let readable = texts.compactMap { $0 }.filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
    return readable.first(where: isLinkCode) ?? readable.first
}

/// The camera sees the same code many times a second: only a code unlike the last one counts.
struct RepeatedCodes {
    private var last: String?

    mutating func isNew(_ code: String) -> Bool {
        defer { last = code }
        return code != last
    }
}

/// Whether the app may use the camera, as the person last answered.
enum CameraAccess: Equatable {
    case granted
    case notAsked
    case refused

    static var current: CameraAccess {
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            .granted
        case .notDetermined:
            .notAsked
        default:
            .refused
        }
    }

    /// Asks the person, once; later answers come from Settings.
    static func ask() async -> CameraAccess {
        await AVCaptureDevice.requestAccess(for: .video) ? .granted : .refused
    }
}
