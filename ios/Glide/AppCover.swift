import GlideKit
import SwiftUI
import UIKit

/// What the app switcher shows instead of other computers' screens. iOS photographs a window right after it went to the
/// background, so this is a plain view that is there at once.
@MainActor
final class AppCover {
    static let shared = AppCover()
    private var covers: [ObjectIdentifier: UIView] = [:]

    func start() {
        let n = NotificationCenter.default
        n.addObserver(self, selector: #selector(leaves), name: UIScene.didEnterBackgroundNotification, object: nil)
        n.addObserver(self, selector: #selector(returns), name: UIScene.didActivateNotification, object: nil)
        n.addObserver(self, selector: #selector(ends), name: UIScene.didDisconnectNotification, object: nil)
    }

    /// Drawn beforehand: a SwiftUI view draws its `Canvas` only with the next frame, and that is after the photograph.
    /// For light and dark: iOS photographs both.
    private lazy var drawing: UIImage? = {
        let asset = UIImageAsset(), width: CGFloat = 800
        for (scheme, style) in [(ColorScheme.light, UIUserInterfaceStyle.light), (.dark, .dark)] {
            let r = ImageRenderer(content: Ribbons().frame(width: width, height: width / ScreenRows.unseen).environment(\.colorScheme, scheme))
            r.scale = 2
            if let image = r.uiImage { asset.register(image, with: UITraitCollection(userInterfaceStyle: style)) }
        }
        return asset.image(with: .current)
    }()

    @objc private func leaves(_ n: Notification) {
        guard let scene = n.object as? UIWindowScene, scene.session.role == .windowApplication, covers[ObjectIdentifier(scene)] == nil, let w = scene.windows.first(where: { $0.rootViewController != nil }),
              AppModel.shared.showsPictures || w.rootViewController?.presentedViewController is SessionController || w.rootViewController is ExtraDisplayController else { return }
        // Over everything in the window, a sheet too.
        let c = UIImageView(image: drawing)
        c.backgroundColor = UIColor(Theme.page)
        c.contentMode = .scaleAspectFit
        c.frame = w.bounds
        c.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        w.addSubview(c)
        covers[ObjectIdentifier(scene)] = c
    }

    @objc private func returns(_ n: Notification) { ends(n) }

    @objc private func ends(_ n: Notification) {
        guard let scene = n.object as? UIScene else { return }
        covers.removeValue(forKey: ObjectIdentifier(scene))?.removeFromSuperview()
    }
}
