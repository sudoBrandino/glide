import AppKit
import GlideCore
import Network
import SwiftUI
import Testing
@testable import glide_host

/// The main window, built but never shown.
@Suite(.serialized) @MainActor struct ComputerWindowTests {
    private static let frame = "NSWindow Frame GlideViewerConnections"
    /// Most of the time there is no news about updates over the list.
    private static let news = [nil, news(lines: 1)]

    private static func news(lines: Int) -> UpdateShown {
        UpdateShown(title: "Glide 1.0.1 is here", text: String(repeating: "What is new in this version, in some words. ", count: lines * 2 - 1),
                    buttons: [.init(.install, "Update")], close: .later)
    }

    /// The window as it comes up with `saved` as its last frame.
    private func window<T>(_ news: UpdateShown? = nil, saved: String? = nil, _ computers: [SavedConnection] = [], _ check: (NSWindow) throws -> T) rethrows -> T {
        let d = UserDefaults.standard, before = d.object(forKey: Self.frame)
        d.set(saved, forKey: Self.frame)
        let list = ConnectionListController(updates: UpdatesModel(card: UpdateCard(state: UpdateShown(title: "Glide")), banner: news),
                                            load: { ViewerConfig(connections: computers) })
        list.window.layoutIfNeeded()
        defer {
            list.window.setFrameAutosaveName("")
            d.set(before, forKey: Self.frame)
        }
        return try check(list.window)
    }

    private func views<V: NSView>(_ type: V.Type, in v: NSView?) -> [V] { (v?.subviews ?? []).flatMap { [$0 as? V].compactMap { $0 } + views(type, in: $0) } }

    private func resize(_ w: NSWindow, _ width: CGFloat, _ height: CGFloat) {
        w.setFrame(NSRect(x: 0, y: 0, width: width, height: height), display: false)
        w.layoutIfNeeded()
    }

    @Test(arguments: news) func aNewWindowHasItsSize(_ news: UpdateShown?) {
        window(news) { #expect($0.contentLayoutRect.size == NSSize(width: 660, height: 480)) }
    }

    @Test(arguments: news) func itTakesEverySizeFromTheSmallestOn(_ news: UpdateShown?) {
        window(news) { w in
            for size in [w.minSize, NSSize(width: 1400, height: 800), NSSize(width: 700, height: 340)] {
                resize(w, size.width, size.height)
                #expect(w.frame.size == size)
            }
        }
    }

    @Test(arguments: news) func aSavedSizeComesBack(_ news: UpdateShown?) {
        window(news, saved: "100 100 800 600 0 0 1512 944 ") { #expect($0.frame.size == NSSize(width: 800, height: 600)) }
        // Too small: as small as it may be.
        window(news, saved: "100 100 210 300 0 0 1512 944 ") { #expect($0.frame.size == $0.minSize) }
    }

    /// The list behind a session showed "Not paired yet" and "Never connected" until somebody clicked on it.
    @Test func theListFollowsASession() throws {
        var config = ViewerConfig(connections: [SavedConnection(name: "Desk", address: "desk.local")])
        let list = ConnectionListController(updates: UpdatesModel(card: UpdateCard(state: UpdateShown(title: "Glide")), banner: nil), load: { config })
        defer { list.window.setFrameAutosaveName("") }
        list.window.setContentSize(NSSize(width: 660, height: 480))
        let texts = {
            list.window.layoutIfNeeded()
            return views(NSTextField.self, in: list.window.contentView).map(\.stringValue)
        }
        list.refresh()
        #expect(texts().contains("Not paired yet") && texts().contains("Never connected"))
        let c = config.connections[0], t = try #require(c.target)
        config.pin(t, key: Data(repeating: 7, count: 32), name: "DESK-PC", at: Date())
        config.markConnected(id: c.id, target: t, at: Date())
        list.refresh()
        #expect(texts().contains("Paired with DESK-PC") && texts().contains("Last used just now"))
    }

    @Test func guidanceFollowsTheSelectedComputerWithoutConnecting() throws {
        let mac = SavedConnection(name: "Office", platform: "mac", address: "office.local")
        let pc = SavedConnection(name: "Desk", address: "desk.local", system: .windows)
        let broken = SavedConnection(name: "Old", address: "")
        var config = ViewerConfig(connections: [mac, pc, broken])
        let list = ConnectionListController(load: { config })
        defer { list.window.setFrameAutosaveName("") }
        list.onConnect = { _ in Issue.record("Changing selection opened a connection") }
        func shows(_ computer: SavedConnection, _ text: String) -> Bool {
            list.reload(select: computer.id)
            return views(NSTextField.self, in: list.window.contentView).contains {
                $0.stringValue.contains(text) && $0.toolTip == $0.stringValue
            }
        }
        #expect(shows(pc, "type the code there"))
        #expect(shows(mac, "compare the codes"))
        #expect(shows(broken, "More → Edit"))
        let target = try #require(pc.target)
        config.pin(target, key: Data(repeating: 7, count: 32), name: "Desk", at: Date())
        #expect(shows(pc, "Paired."))
        #expect(shows(mac, "compare the codes"))
    }

    /// An update, its progress and an error come and go while the window is open.
    @Test func theWindowKeepsItsSizeWhileNewsComesAndGoes() throws {
        let news = UpdatesModel(card: UpdateCard(state: UpdateShown(title: "Glide")), banner: nil)
        let list = ConnectionListController(updates: news, load: { ViewerConfig() }), w = list.window
        defer { w.setFrameAutosaveName("") }
        let banner = try #require(views(NSHostingView<UpdateBanner>.self, in: w.contentView).first)
        let shown: [UpdateShown?] = [Self.news(lines: 1), UpdateShown(title: "Downloading…", busy: .share(0.4)), nil,
                                     UpdateShown(title: "The update failed", text: "No connection to getglide.dev.", problem: true, buttons: [.init(.install, "Try Again")], close: .later), nil]
        for size in [w.minSize, NSSize(width: 800, height: 600)] {
            resize(w, size.width, size.height)
            for b in shown {
                news.banner = b
                RunLoop.main.run(until: Date() + 0.1)
                w.layoutIfNeeded()
                #expect(w.frame.size == size)
                #expect(banner.frame.width == size.width)
                #expect(b == nil ? banner.frame.height == 0 : banner.frame.height > 30)
            }
        }
    }

    @Test func newsThatWrapsHasTheRoom() throws {
        func height(_ lines: Int, _ width: CGFloat) throws -> CGFloat {
            try window(Self.news(lines: lines)) { w in
                resize(w, width, 480)
                RunLoop.main.run(until: Date() + 0.1)
                w.layoutIfNeeded()
                return try #require(views(NSHostingView<UpdateBanner>.self, in: w.contentView).first).frame.height
            }
        }
        let one = try height(1, 1400)
        #expect(try height(3, 1400) == one)
        #expect(try height(3, 540) > one + 20)
    }

    @Test func connectStaysAtTheRight() throws {
        for computers in [[], [SavedConnection(name: "Studio PC", address: "192.0.2.10")]] {
            try window(nil, computers) { w in
                let connect = try #require(views(NSButton.self, in: w.contentView).first { $0.title == "Connect" })
                #expect(connect.convert(connect.bounds, to: nil).maxX == w.frame.width - 20)
            }
        }
    }

    @Test func theFirstComputerIsNotUnderItsGroup() throws {
        let many = (1...20).map { SavedConnection(name: "Computer \($0)", address: "192.0.2.\($0)", group: "Home") }
        try window(nil, many) { w in
            let table = try #require(views(NSTableView.self, in: w.contentView).first)
            #expect(table.selectedRow == 1)
            #expect(table.visibleRect.minY <= table.rect(ofRow: 0).minY)
        }
    }

    @Test func nearbyIsAsWideAsTheFields() throws {
        let editor = ConnectionEditor(title: "Add Computer", saveTitle: "Add", draft: ConnectionDraft(), groups: [], looksNearby: true)
        editor.panel.layoutIfNeeded()
        let address = try #require(views(NSTextField.self, in: editor.panel.contentView).first { $0.placeholderString?.contains("gaming-pc.local") == true })
        #expect(editor.nearby?.frame.width == address.frame.width)
    }

    @Test func firstRunOpensHostSettingsWithoutConnecting() throws {
        var config = ViewerConfig()
        let list = ConnectionListController(load: { config })
        defer { list.window.setFrameAutosaveName("") }
        var settings = 0, connections = 0
        list.onThisComputer = { settings += 1 }
        list.onConnect = { _ in connections += 1 }
        let buttons = views(NSButton.self, in: list.window.contentView)
        let host = try #require(buttons.first { $0.title == "Set Up This Mac…" })
        let add = try #require(buttons.first { $0.title == "Add Computer…" && $0.keyEquivalent == "\r" })
        #expect(!host.isHiddenOrHasHiddenAncestor && !add.isHiddenOrHasHiddenAncestor)
        host.performClick(nil)
        #expect(settings == 1 && connections == 0)
        config.connections = [SavedConnection(name: "Desk", address: "desk.local")]
        list.reload()
        #expect(host.isHiddenOrHasHiddenAncestor && add.keyEquivalent.isEmpty)
    }

    @Test func addingCanAlsoConnectButEditingOnlySaves() throws {
        let draft = ConnectionDraft(address: "desk.local")
        let editor = ConnectionEditor(title: "Add Computer", saveTitle: "Add", draft: draft, groups: [], looksNearby: true, offerConnect: true)
        var choices: [Bool] = []
        editor.onSave = { _, connect in choices.append(connect); return nil }
        let buttons = views(NSButton.self, in: editor.panel.contentView)
        let primary = try #require(buttons.first { $0.keyEquivalent == "\r" })
        #expect(primary.title == "Add and Connect")
        let only = try #require(buttons.first { $0.title == "Add Only" })
        only.performClick(nil)
        primary.performClick(nil)
        #expect(choices == [false, true])
        let edit = ConnectionEditor(title: "Edit", saveTitle: "Save", draft: draft, groups: [])
        #expect(views(NSButton.self, in: edit.panel.contentView).first { $0.keyEquivalent == "\r" }?.title == "Save")
    }

    /// It said "Can't listen on port 7420" for up to half a minute after Glide was listening again.
    @Test func theBottomLineFollowsTheHost() async throws {
        let list = ConnectionListController(load: { ViewerConfig() })
        defer { list.window.setFrameAutosaveName("") }
        var line = "Can't listen"
        list.thisComputer = { (line, "Settings…") }
        list.refreshFooter()
        let shown = try #require(views(NSTextField.self, in: list.window.contentView).first { $0.stringValue == line })
        line = "Ready."
        HostStatus.shared.update { _ in }
        for _ in 0..<100 where shown.stringValue != line { try await Task.sleep(for: .milliseconds(20)) }
        #expect(shown.stringValue == line)
    }

    @Test func aPortThatAnOlderGlideStillHasIsNoErrorAtFirst() {
        #expect((0..<10).allSatisfy { Server.listenProblem(.posix(.EADDRINUSE), on: "port 7420", failures: $0) == nil })
        for (error, failures) in [(NWError.posix(.EADDRINUSE), 10), (.posix(.EADDRINUSE), .max), (.posix(.EACCES), 0)] {
            #expect(Server.listenProblem(error, on: "port 7420", failures: failures)?.hasPrefix("Can't listen on port 7420") == true)
        }
    }

    @Test func aFailedConnectionIsToldInWords() {
        #expect(NWError.posix(.ECONNREFUSED).words == "Connection refused")
    }

    @Test func aNameThatIsNotFoundIsNotTheFirewall() {
        #expect(NWError.dns(-65554).nameUnknown && NWError.dns(-65538).nameUnknown)
        // DNS didn't answer, or the computer didn't: the name may be right.
        #expect(!NWError.dns(-65568).nameUnknown && !NWError.posix(.ETIMEDOUT).nameUnknown)
        let text = ViewerStatusText.nameUnknown("nobody.invalid")
        #expect(text.contains("“nobody.invalid” wasn't found") && !text.contains("irewall"))
    }

    @Test func localNetworkDenialTakesPriorityAcrossPorts() {
        let failure = DialFailure()
        failure.record(.posix(.ETIMEDOUT), reason: nil)
        #expect(failure.hint(for: "studio") == nil)
        failure.record(.dns(-65554), reason: nil)
        #expect(failure.hint(for: "studio") == ViewerStatusText.nameUnknown("studio"))
        failure.record(.posix(.EACCES), reason: .localNetworkDenied)
        failure.record(.dns(-65554), reason: nil)
        #expect(failure.hint(for: "studio")?.contains("System Settings → Privacy & Security → Local Network") == true)
    }

    @Test func theCardsButtonsAreInItsMiddle() throws {
        let card = SessionCardView()
        card.widthAnchor.constraint(equalToConstant: 420).isActive = true
        for shown in [SessionCard.retrying(title: "Can't connect", detail: "No answer", secondsRemaining: 2), .stopped(title: "Can't connect", detail: "No answer")] {
            card.render(shown)
            card.layoutSubtreeIfNeeded()
            let buttons = views(NSButton.self, in: card).map { $0.convert($0.bounds, to: card) }
            #expect(buttons.count == 2)
            let left = try #require(buttons.map(\.minX).min()), right = try #require(buttons.map(\.maxX).max())
            #expect(abs(left - (420 - right)) <= 1)
        }
    }
}
