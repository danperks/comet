// Full-screen QR scanner (VisionKit) for the desktop's pairing code. Camera
// access is asked for only when the user taps Scan.

import AVFoundation
import UIKit
import VisionKit

enum QRScanner {
    /// Scan one QR code; `found` gets its text. `unavailable` explains why
    /// scanning can't start (no camera, access denied).
    @MainActor
    static func present(from host: UIViewController, found: @escaping (String) -> Void,
                        unavailable: @escaping (String) -> Void) {
        guard DataScannerViewController.isSupported else {
            unavailable("This device can't scan codes. Enter the address instead.")
            return
        }
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            show(from: host, found: found, unavailable: unavailable)
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { granted in
                DispatchQueue.main.async {
                    if granted {
                        show(from: host, found: found, unavailable: unavailable)
                    } else {
                        unavailable(deniedMessage)
                    }
                }
            }
        default:
            unavailable(deniedMessage)
        }
    }

    private static let deniedMessage = "Camera access is off for Zeron. Allow it in Settings, or enter the address instead."

    @MainActor
    private static func show(from host: UIViewController, found: @escaping (String) -> Void,
                             unavailable: @escaping (String) -> Void) {
        guard DataScannerViewController.isAvailable else {
            unavailable(deniedMessage)
            return
        }
        let scanner = DataScannerViewController(recognizedDataTypes: [.barcode(symbologies: [.qr])],
                                                qualityLevel: .balanced, isHighlightingEnabled: true)
        let coordinator = Coordinator(found: found)
        scanner.delegate = coordinator
        let nav = UINavigationController(rootViewController: scanner)
        scanner.navigationItem.title = "Scan the code on your Mac"
        scanner.navigationItem.leftBarButtonItem = UIBarButtonItem(systemItem: .cancel, primaryAction: UIAction { [weak nav] _ in
            nav?.dismiss(animated: true)
        })
        objc_setAssociatedObject(scanner, &coordinatorKey, coordinator, .OBJC_ASSOCIATION_RETAIN)
        nav.modalPresentationStyle = .fullScreen
        host.present(nav, animated: true) {
            try? scanner.startScanning()
        }
    }

    private static var coordinatorKey: UInt8 = 0

    private final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        private let found: (String) -> Void
        private var done = false

        init(found: @escaping (String) -> Void) { self.found = found }

        func dataScanner(_ scanner: DataScannerViewController, didAdd items: [RecognizedItem], allItems: [RecognizedItem]) {
            deliver(items, from: scanner)
        }

        func dataScanner(_ scanner: DataScannerViewController, didTapOn item: RecognizedItem) {
            deliver([item], from: scanner)
        }

        private func deliver(_ items: [RecognizedItem], from scanner: DataScannerViewController) {
            guard !done else { return }
            for case let .barcode(code) in items {
                guard let text = code.payloadStringValue, text.contains("://"), SelfHost.normalize(text) != nil else { continue }
                done = true
                scanner.stopScanning()
                scanner.navigationController?.dismiss(animated: true) { self.found(text) }
                return
            }
        }
    }
}
