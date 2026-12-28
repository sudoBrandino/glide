import SwiftUI
import UIKit

@main
struct GlideApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    init() { Preferences.register() }

    var body: some Scene {
        WindowGroup { ComputerList().tint(Theme.accent) }
            .commands {
                // ⌘N adds a computer and ⌘, opens Glide's own settings (`ComputerList`), as in the desktop apps.
                CommandGroup(replacing: .newItem) {}
                CommandGroup(replacing: .appSettings) {}
            }
    }
}

final class AppDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        AppCover.shared.start()
        return true
    }

    func application(_ application: UIApplication, configurationForConnecting session: UISceneSession, options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let c = UISceneConfiguration(name: nil, sessionRole: session.role)
        if session.role == .windowExternalDisplayNonInteractive { c.delegateClass = MonitorScene.self }
        else if ExtraScene.isMeant(session, options) { c.delegateClass = ExtraScene.self }
        return c
    }
}
