import GlideKit
import SwiftUI
import UIKit

/// A window with another display of a session's computer (iPad). It only shows: the session belongs to its own window.
@MainActor
final class ExtraDisplayController: PictureController {
    let model: ExtraDisplayModel
    private static let all = NSHashTable<ExtraDisplayController>.weakObjects()

    init(_ model: ExtraDisplayModel) {
        self.model = model
        super.init(model, overlay: UIHostingController(rootView: ExtraOverlay(model: model)))
        Self.all.add(self)
        model.onClose = { [weak self] in self?.closeWindow() }
    }

    required init?(coder: NSCoder) { nil }

    // MARK: Windows

    static func window(of display: UInt32, _ link: SessionLink) -> ExtraDisplayController? {
        all.allObjects.first { $0.model.link === link && $0.model.display == display && $0.viewIfLoaded?.window != nil }
    }

    static func open(_ display: UInt32, of session: SessionModel) {
        let options = UIWindowScene.ActivationRequestOptions()
        options.requestingScene = session.picture.window?.windowScene
        let a = ExtraScene.activity(session.id, display)
        UIApplication.shared.activateSceneSession(for: UISceneSessionActivationRequest(role: .windowApplication, userActivity: a, options: options)) { [weak session] e in
            viewerLog("no window for the display: \(e.localizedDescription)")
            DispatchQueue.main.async { session?.say("iPadOS didn't open another window.") }
        }
    }

    func bringForward(from scene: UIScene?) {
        guard let s = view.window?.windowScene?.session else { return }
        let options = UIWindowScene.ActivationRequestOptions()
        options.requestingScene = scene
        UIApplication.shared.activateSceneSession(for: UISceneSessionActivationRequest(session: s, options: options)) { viewerLog("the window didn't come forward: \($0.localizedDescription)") }
    }

    private func closeWindow() {
        stopPads()
        endBackground()
        view.endEditing(true)
        guard let s = viewIfLoaded?.window?.windowScene?.session else { return }
        UIApplication.shared.requestSceneSessionDestruction(s, options: nil) { viewerLog("the window didn't close: \($0.localizedDescription)") }
    }

    // MARK: As a picture

    override var touchable: [CGRect] { [model.controlFrame, model.hints.isEmpty ? .zero : model.hintFrame] }
    override func focus() { model.focus() }
    override func showWindow(_ on: Bool) { model.setVisible(on) }
}

/// The scene of such a window.
final class ExtraScene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private static let type = (Bundle.main.bundleIdentifier ?? "glide") + ".display"
    private static let mark = "display"

    static func activity(_ session: UUID, _ display: UInt32) -> NSUserActivity {
        let a = NSUserActivity(activityType: type)
        a.isEligibleForHandoff = false
        a.addUserInfoEntries(from: ["session": session.uuidString, "display": Int(display)])
        return a
    }

    private static func find(_ session: UISceneSession, _ options: UIScene.ConnectionOptions) -> NSUserActivity? {
        options.userActivities.first { $0.activityType == type } ?? session.stateRestorationActivity.flatMap { $0.activityType == type ? $0 : nil }
    }

    static func isMeant(_ session: UISceneSession, _ options: UIScene.ConnectionOptions) -> Bool {
        session.role == .windowApplication && (find(session, options) != nil || session.userInfo?[mark] != nil)
    }

    private var controller: ExtraDisplayController? { window?.rootViewController as? ExtraDisplayController }

    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let w = UIWindow(windowScene: scene)
        window = w
        session.userInfo = [Self.mark: true]
        if let info = Self.find(session, options)?.userInfo, let id = (info["session"] as? String).flatMap(UUID.init), let display = (info["display"] as? Int).flatMap(UInt32.init(exactly:)),
           let running = SessionModel.running(id) {
            let m = ExtraDisplayModel(running, display: display)
            scene.title = m.screenName
            w.rootViewController = ExtraDisplayController(m)
        } else {
            // iOS brought back a window of a session that is over, after a restart for example.
            w.rootViewController = UIHostingController(rootView: ComputerList().tint(Theme.accent))
        }
        w.makeKeyAndVisible()
    }

    /// While the app runs, iOS may take the window's memory and make it again later.
    func stateRestorationActivity(for scene: UIScene) -> NSUserActivity? {
        guard let m = controller?.model, let s = m.session else { return nil }
        return Self.activity(s.id, m.display)
    }

    func sceneDidDisconnect(_ scene: UIScene) {
        // Closed by the person, or by iOS: no picture for nobody.
        controller?.model.onClose = {}
        controller?.model.close()
        controller?.stopPads()
        controller?.endBackground()
        window = nil
    }
}

/// Over the picture of another display.
private struct ExtraOverlay: View {
    @ObservedObject var model: ExtraDisplayModel

    var body: some View {
        ZStack {
            VStack(spacing: 8) {
                ExtraWords(model: model)
                Spacer(minLength: 0)
            }
            .padding(12)
            .environment(\.colorScheme, .dark)
            GeometryReader { g in
                EdgeBar(model: model, size: g.size, count: 2) { isRight in
                    KeyboardButton(model: model, isRight: isRight)
                    BarButton(title: model.zoomTitle, symbol: model.zoomSymbol, isRight: isRight) {
                        model.showsBar = false
                        model.controls.toggleZoom()
                    }
                } end: { isRight in
                    BarButton(title: "Close this window", symbol: "xmark", isRight: isRight) { model.close() }
                        .accessibilityIdentifier("close-window")
                }
            }
            if !model.hints.isEmpty { HintStrip(model: model) }
        }
        .animation(.easeOut(duration: 0.18), value: model.notice)
        .animation(.easeOut(duration: 0.12), value: model.isLeaving)
    }
}

/// What there is to say about it: why there is no picture, and that letting go closes it.
struct ExtraWords: View {
    @ObservedObject var model: ExtraDisplayModel

    var body: some View {
        if let w = model.words { Toast(text: [w.title, w.detail].compactMap { $0 }.joined(separator: "\n"), symbol: "display") }
        else if let text = model.state.silence { Toast(text: text, symbol: "wifi.exclamationmark") }
        if model.isLeaving { Toast(text: "Let go to close") } else if let text = model.notice { Toast(text: text) }
    }
}
