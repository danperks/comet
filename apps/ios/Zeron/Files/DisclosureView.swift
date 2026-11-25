// A tree row's folder disclosure: a chevron that turns open, or a spinner
// while the folder's listing loads. Its cell keeps one for life, so a row
// changes state in place and only that row animates.

import UIKit

final class DisclosureView: UIView {
    enum State: Hashable {
        /// A file: the slot stays empty so names line up.
        case none
        case closed
        case open
        case loading
    }

    private(set) var state = State.none
    private let chevron = UIImageView(image: UIImage(systemName: "chevron.right", withConfiguration: UIImage.SymbolConfiguration(pointSize: 11, weight: .semibold)))
    private let spinner = UIActivityIndicatorView(style: .medium)

    override init(frame: CGRect) {
        super.init(frame: CGRect(x: 0, y: 0, width: 14, height: 14))
        chevron.tintColor = Palette.tertiary
        chevron.contentMode = .center
        chevron.alpha = 0
        spinner.color = Palette.tertiary
        spinner.hidesWhenStopped = true
        spinner.transform = CGAffineTransform(scaleX: 0.65, y: 0.65)
        addSubview(chevron)
        addSubview(spinner)
        isUserInteractionEnabled = false
    }

    required init?(coder: NSCoder) { fatalError() }

    override var intrinsicContentSize: CGSize { CGSize(width: 14, height: 14) }

    override func layoutSubviews() {
        super.layoutSubviews()
        let center = CGPoint(x: bounds.midX, y: bounds.midY)
        chevron.bounds = CGRect(x: 0, y: 0, width: 14, height: 14)
        chevron.center = center
        spinner.center = center
    }

    /// `animated` turns the chevron and cross-fades the spinner; otherwise
    /// the state is applied at once (a reused cell showing another row).
    func set(_ next: State, animated: Bool) {
        let changed = next != state
        state = next
        if next == .loading { spinner.startAnimating() } else { spinner.stopAnimating() }
        let apply = {
            self.chevron.alpha = next == .closed || next == .open ? 1 : 0
            self.chevron.transform = next == .open ? CGAffineTransform(rotationAngle: .pi / 2) : .identity
        }
        if animated, changed, !UIAccessibility.isReduceMotionEnabled {
            UIView.animate(withDuration: 0.22, delay: 0, options: [.curveEaseOut, .beginFromCurrentState, .allowUserInteraction], animations: apply)
        } else {
            UIView.performWithoutAnimation(apply)
        }
    }
}
