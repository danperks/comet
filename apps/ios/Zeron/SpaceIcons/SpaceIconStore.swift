// Project icons from `GetSpaceIcon` (`zeron_engine::space_icons`): the device
// that owns a space walks its folder once, keeps the verdict, and looks again
// when a new session starts there. It sends the mark it found, drawn to PNG on
// the host when it is an SVG (`raster`), which UIKit cannot render.
// Kept in memory and under Caches/space-icons, so rows draw it at launch, and
// asked again hourly with the fingerprint we hold, so an unchanged icon costs
// a few bytes. A space with no icon is remembered too.

import UIKit

@MainActor
final class SpaceIconStore {
    static let shared = SpaceIconStore()
    /// Posted when an icon arrives; rows redraw their tile.
    static let didChange = Notification.Name("SpaceIconStore.didChange")

    private static let refresh: TimeInterval = 60 * 60
    /// An offline or older host is asked again sooner than a known answer.
    private static let retry: TimeInterval = 10 * 60

    weak var app: AppModel?
    private var images: [String: UIImage] = [:]
    /// The host's `fingerprint` for what we hold (`known` on the next ask).
    private var fingerprints: [String: String] = [:]
    private var nextAsk: [String: Date] = [:]
    private var inFlight: Set<String> = []
    private let directory: URL? = FileManager.default
        .urls(for: .cachesDirectory, in: .userDomainMask).first?
        .appendingPathComponent("space-icons", isDirectory: true)

    /// The icon for `spaceId` if one is known, asking its device when the
    /// last answer is stale. `nil` keeps the caller on the monogram.
    func image(spaceId: String) -> UIImage? {
        if images[spaceId] == nil, nextAsk[spaceId] == nil {
            loadFromDisk(spaceId)
        }
        if nextAsk[spaceId].map({ $0 <= Date() }) ?? true {
            ask(spaceId)
        }
        return images[spaceId]
    }

    private struct Reply: Decodable {
        struct Icon: Decodable {
            let mime: String
            let base64: String
        }
        let icon: Icon?
        let fingerprint: String?
        let unchanged: Bool?
    }

    private func ask(_ spaceId: String) {
        guard !inFlight.contains(spaceId),
              let app,
              let device = app.projectOptions.first(where: { $0.id == spaceId })?.device,
              let relay = app.hostRelay(for: device)
        else { return }
        inFlight.insert(spaceId)
        let known = fingerprints[spaceId]
        Task { [weak self] in
            var params: [String: Any] = ["spaceId": spaceId, "raster": true]
            if let known { params["known"] = known }
            let outcome: Result<Reply, Error>
            do {
                outcome = .success(try await relay.call(method: "GetSpaceIcon", params: params))
            } catch {
                outcome = .failure(error)
            }
            self?.finish(spaceId, outcome)
        }
    }

    private func finish(_ spaceId: String, _ outcome: Result<Reply, Error>) {
        inFlight.remove(spaceId)
        switch outcome {
        case let .success(reply):
            nextAsk[spaceId] = Date().addingTimeInterval(Self.refresh)
            if reply.unchanged == true {
                touch(spaceId)
                return
            }
            let data = reply.icon.flatMap { Data(base64Encoded: $0.base64) }
            let image = data.flatMap(UIImage.init(data:))
            fingerprints[spaceId] = image == nil && reply.icon != nil ? nil : reply.fingerprint
            store(spaceId, data: image == nil ? nil : data, fingerprint: fingerprints[spaceId])
            guard images[spaceId] != image else { return }
            images[spaceId] = image
            NotificationCenter.default.post(name: Self.didChange, object: self)
        case .failure:
            nextAsk[spaceId] = Date().addingTimeInterval(Self.retry)
        }
    }

    // MARK: Disk

    private func file(_ spaceId: String, _ ext: String) -> URL? {
        let name = spaceId.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? spaceId
        return directory?.appendingPathComponent("\(name).\(ext)")
    }

    private func loadFromDisk(_ spaceId: String) {
        let fm = FileManager.default
        for (ext, hasIcon) in [("img", true), ("none", false)] {
            guard let url = file(spaceId, ext),
                  let written = (try? fm.attributesOfItem(atPath: url.path))?[.modificationDate] as? Date
            else { continue }
            if hasIcon {
                images[spaceId] = (try? Data(contentsOf: url)).flatMap(UIImage.init(data:))
            }
            // Only vouch for what actually loaded, or the host would keep
            // answering "unchanged" to an icon we cannot draw.
            if !hasIcon || images[spaceId] != nil,
               let fp = file(spaceId, "fp").flatMap({ try? String(contentsOf: $0, encoding: .utf8) }), !fp.isEmpty {
                fingerprints[spaceId] = fp
            }
            nextAsk[spaceId] = written.addingTimeInterval(Self.refresh)
            return
        }
    }

    private func store(_ spaceId: String, data: Data?, fingerprint: String?) {
        guard let directory, let icon = file(spaceId, "img"), let none = file(spaceId, "none"),
              let fp = file(spaceId, "fp") else { return }
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try? FileManager.default.removeItem(at: data == nil ? icon : none)
        try? (data ?? Data()).write(to: data == nil ? none : icon, options: .atomic)
        if let fingerprint {
            try? Data(fingerprint.utf8).write(to: fp, options: .atomic)
        } else {
            try? FileManager.default.removeItem(at: fp)
        }
    }

    /// The host confirmed what we hold: restart the refresh clock on disk too.
    private func touch(_ spaceId: String) {
        for ext in ["img", "none"] {
            guard let url = file(spaceId, ext), FileManager.default.fileExists(atPath: url.path) else { continue }
            try? FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: url.path)
        }
    }
}
