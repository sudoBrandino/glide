import GlideKit
import SwiftUI
import UIKit

/// What the app switcher shows instead of other computers' screens. iOS photographs a window right after it went to the
/// background, so this is a plain view that is there at once.
@MainActor
final class AppCover {
    static let shared = AppCover()
    private var covers: [ObjectIdentifier: UIHostingController<Cover>] = [:]

    func start() {
        let n = NotificationCenter.default
        n.addObserver(self, selector: #selector(leaves), name: UIScene.didEnterBackgroundNotification, object: nil)
        n.addObserver(self, selector: #selector(returns), name: UIScene.didActivateNotification, object: nil)
        n.addObserver(self, selector: #selector(ends), name: UIScene.didDisconnectNotification, object: nil)
    }

    @objc private func leaves(_ n: Notification) {
        guard let scene = n.object as? UIWindowScene, scene.session.role == .windowApplication, covers[ObjectIdentifier(scene)] == nil, let w = scene.windows.first(where: { $0.rootViewController != nil }),
              AppModel.shared.showsPictures || w.rootViewController?.presentedViewController is SessionController else { return }
        // Over everything in the window, a sheet too.
        let c = UIHostingController(rootView: Cover())
        c.view.frame = w.bounds
        c.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        w.addSubview(c.view)
        c.view.layoutIfNeeded()
        covers[ObjectIdentifier(scene)] = c
    }

    @objc private func returns(_ n: Notification) { ends(n) }

    @objc private func ends(_ n: Notification) {
        guard let scene = n.object as? UIScene else { return }
        covers.removeValue(forKey: ObjectIdentifier(scene))?.view.removeFromSuperview()
    }
}

private struct Cover: View {
    var body: some View {
        ZStack {
            Theme.page.ignoresSafeArea()
            Ribbons().aspectRatio(ScreenRows.unseen, contentMode: .fit)
        }
    }
}
