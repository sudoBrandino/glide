import GlideKit
import UIKit

/// A connected monitor: the picture goes there, and this device becomes its trackpad and keyboard.
@MainActor
final class Monitor {
    static let shared = Monitor()
    static let changed = Notification.Name("glide.monitor.changed")

    fileprivate var view: MonitorView? { didSet { NotificationCenter.default.post(name: Monitor.changed, object: nil) } }
    private weak var user: SessionModel?

    /// true: the session's picture is on the monitor.
    func take(_ m: SessionModel) -> Bool {
        guard let view, user == nil || user === m else { return false }
        guard user !== m || m.picture.superview !== view else { return true }
        user = m
        view.show(m)
        return true
    }

    func release(_ m: SessionModel) {
        guard user === m else { return }
        user = nil
        view?.model = nil
        m.picture.removeFromSuperview()
        NotificationCenter.default.post(name: Monitor.changed, object: nil)
    }

    fileprivate func gone(_ v: MonitorView) {
        guard view === v else { return }
        user = nil
        view = nil
    }
}

@MainActor
final class MonitorView: UIView {
    fileprivate weak var model: SessionModel?
    private var fit = Viewport()

    fileprivate func show(_ m: SessionModel) {
        model = m
        backgroundColor = .black
        addSubview(m.picture)
        m.setMonitor(window.map { CGSize(width: $0.bounds.width * $0.screen.scale, height: $0.bounds.height * $0.screen.scale) } ?? bounds.size)
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        guard let model, model.picture.superview == self else { return }
        model.picture.frame = bounds
        fit.setContent(model.controls.viewport.content)
        fit.setBounds(bounds)
        model.picture.place(fit.rect, content: fit.content, ring: false, pointer: model.state.phase == .streaming ? model.controls.pointer.position : nil)
    }
}

/// The scene that iOS makes for a monitor.
final class MonitorScene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private let view = MonitorView()

    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let w = UIWindow(windowScene: scene), c = UIViewController()
        c.view = view
        w.rootViewController = c
        w.isHidden = false
        window = w
        Monitor.shared.view = view
    }

    func sceneDidDisconnect(_ scene: UIScene) {
        Monitor.shared.gone(view)
        window = nil
    }
}
