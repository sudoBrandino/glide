import Foundation
@testable import GlideCore
import Testing

/// Who has this Mac's files open, and what its person is told (PROTOCOL.md §15.1, §15.5).
@Suite struct HostVisitsTests {
    private typealias Box = FilesGoOnTests.Box

    private func visits() -> (HostVisits, Box<[HostVisits.Notice]>) {
        let said = Box([HostVisits.Notice]()), v = HostVisits { n in said.with { $0.append(n) } }
        v.together = 0.1
        return (v, said)
    }

    private func who(_ id: Int, _ key: UInt8, _ name: String) -> FilesVisitor { FilesVisitor(id: id, key: Data(repeating: key, count: 32), name: name) }

    @Test func eachNewWindowIsToldAndAnInterruptedOneNotAgain() {
        let (v, said) = visits()
        func visit(_ id: Int, _ key: UInt8, lost: Bool) { let w = who(id, key, "Mac"); v.opened(w); v.closed(w, lost: lost) }
        visit(1, 1, lost: false)  // closed on purpose
        visit(2, 1, lost: true)  // new, and then lost
        visit(3, 2, lost: true)  // another computer
        visit(4, 1, lost: true)  // back
        v.sameVisit = 0
        visit(5, 1, lost: false)  // much later
        let told = [1, 2, 3, 5].map { who($0, $0 == 3 ? 2 : 1, "Mac") }
        #expect(said.now == told.flatMap { [.looks($0, alone: true), .over($0)] })
        v.within = 0
        v.looked(who(6, 1, "Mac"))
        #expect(said.now.last == .looks(who(6, 1, "Mac"), alone: false))
    }

    @Test func filesThatFollowEachOtherAreToldTogether() async throws {
        let (v, said) = visits(), docs = URL(fileURLWithPath: "/Users/me/Documents"), glide = URL(fileURLWithPath: "/Users/me/Downloads/Glide")
        let a = docs.appendingPathComponent("a"), b = docs.appendingPathComponent("b")
        v.gotFiles(who(1, 1, "Mac"), files: 1, dir: docs, items: [a])
        v.gotFiles(who(2, 2, "Studio"), files: 1, dir: glide, items: [])
        v.gotFiles(who(1, 1, "Mac"), files: 2, dir: docs, items: [b])
        try await FilesGoOnTests.eventually("both are told") { said.now.count == 2 }
        #expect(said.now.contains(.arrived(text: "Mac put 3 files into Documents", items: [a, b])))
        #expect(said.now.contains(.arrived(text: "Studio put 1 file into Downloads/Glide", items: [])))
        #expect(HostVisits.put("Mac", 5, [docs, glide]) == "Mac put 5 files into 2 folders")
        // The next ones are told again.
        v.gotFiles(who(1, 1, "Mac"), files: 1, dir: docs, items: [a])
        try await FilesGoOnTests.eventually("again") { said.now.count == 3 }
    }

    @Test func aComputerThatComesOftenIsToldAboutThreeTimesAndThenOnce() async throws {
        let (v, said) = visits()
        v.within = 1.5; v.together = 0.004
        let from = Date()
        for i in 0 ..< 5 { v.looked(who(i, 1, "Mac")) }
        v.looked(who(9, 2, "PC"))
        let one = who(6, 1, "Mac")
        v.opened(one); v.closed(one, lost: false)
        #expect(said.now.count == 4, "three of one, and one of the other")
        try await FilesGoOnTests.eventually("the others") { said.now.count == 5 }
        #expect(said.now.last == .more(text: "Mac looked at files on this computer 3 more times") && Date().timeIntervalSince(from) >= 1.4)

        said.with { $0 = [] }
        let docs = URL(fileURLWithPath: "/Users/me/Documents"), start = Date()
        for n in 1 ... 3 {
            v.gotFiles(one, files: 1, dir: docs, items: [])
            try await FilesGoOnTests.eventually("\(n)") { said.now.count == n }
        }
        v.gotFiles(one, files: 2, dir: docs, items: [docs])
        try await Task.sleep(nanoseconds: 50_000_000)
        v.gotFiles(one, files: 3, dir: docs, items: [docs])
        try await FilesGoOnTests.eventually("the rest") { said.now.count == 4 }
        #expect(said.now.last == .arrived(text: "Mac put 5 files into Documents", items: [docs]) && Date().timeIntervalSince(start) >= 1.4)
    }

    private final class S { let moves = Box(false) }

    @Test func aViewerHasOnePlaceAndThereAreFour() {
        let r = SessionRegistry<S>(maxPending: 20, maxPendingPerSource: 20)
        r.isMoving = { $0.moves.now }
        func enter(_ s: S, _ id: Int, _ viewer: UInt8) -> String {
            r.admit(s, source: "a")
            return again(s, id, viewer)
        }
        func again(_ s: S, _ id: Int, _ viewer: UInt8) -> String {
            switch r.enterFiles(s, id: id, viewer: Data([viewer])) {
            case .entered: "in"
            case let .after(old): r.filesOpen.contains { $0 === old } ? "after" : "?"
            case .refused: "no"
            }
        }
        let screen = S(), s = (0 ..< 12).map { _ in S() }
        r.admit(screen, source: "a"); r.authenticated(screen)
        #expect((0 ..< 4).map { enter(s[$0], $0, UInt8($0)) } == ["in", "in", "in", "in"])
        #expect(enter(s[4], 4, 9) == "no" && r.current === screen && r.all.count == 5)
        // The same viewer again: only once the one before it has left, and never an older one after a newer one.
        // One waits, the newest.
        #expect(enter(s[5], 5, 2) == "after" && enter(s[6], 6, 2) == "after" && again(s[5], 5, 2) == "no" && r.pendingCount == 1)
        #expect(enter(s[5], 5, 2) == "no" && again(s[6], 6, 2) == "after")
        r.ended(s[2])
        #expect(again(s[6], 6, 2) == "in" && r.pendingCount == 0)
        // One that nobody admitted, or that is there already.
        #expect(again(s[7], 7, 7) == "no" && again(s[6], 6, 2) == "no" && r.filesOpen.count == 4)

        // A managed session waits for what is copied, not for a window that is only open.
        r.ended(screen)
        s[6].moves.with { $0 = true }
        #expect(r.filesMoving && !r.reserveManaged())
        s[6].moves.with { $0 = false }
        #expect(!r.filesMoving && r.reserveManaged() && r.filesOpen.count == 4)
        r.filesOpen.forEach { r.ended($0) }
        #expect(enter(s[8], 8, 1) == "no" && r.all.isEmpty)
        r.releaseManaged()
        #expect(enter(s[9], 9, 1) == "in")
    }

    @Test func theSwitchIsOnUnlessItWasTurnedOff() {
        #expect(FileSettings.showsFolders(nil) && FileSettings.showsFolders(FileSettings(receive: false)))
        #expect(!FileSettings.showsFolders(FileSettings(folders: false)) && !FileSettings.showsFolders(FileSettings(enabled: false)))
    }
}
