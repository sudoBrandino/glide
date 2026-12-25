import Foundation
@testable import GlideCore
import Testing

/// Who gets what from the file system for copied files. Only the kernel reaches its socket, and it says for which
/// user each request is.
@Suite struct NfsServerTests {
    private final class OneFile: NfsFiles {
        func node(_ id: UInt64) -> NfsNode? {
            switch id {
            case NfsAnswers.root: NfsNode(name: "", isDir: true)
            case 2: NfsNode(name: "secret name", isDir: false, size: 6)
            default: nil
            }
        }
        func child(_ dir: UInt64, _ name: String) -> UInt64? { dir == NfsAnswers.root && name == "secret name" ? 2 : nil }
        func children(_ dir: UInt64) -> [UInt64] { dir == NfsAnswers.root ? [2] : [] }
        func read(_ id: UInt64, offset: UInt64, count: Int, _ done: @escaping @Sendable (Result<Data, NfsStatus>) -> Void) {
            done(.success(Data("inside".utf8).dropFirst(Int(offset)).prefix(count)))
        }
    }

    private final class Box: @unchecked Sendable { var data = Data() }
    private let answers = NfsAnswers(OneFile(), uid: 501, gid: 20, start: 7)

    /// The answer's own part, from its status on.
    private func ask(_ user: UInt32?, _ program: UInt32, _ procedure: UInt32, _ body: (inout XdrWriter) -> Void = { _ in }) throws -> (status: UInt32, all: Data) {
        var w = XdrWriter()
        for v in [9, 0, 2, program, 3, procedure] { w.u32(v) }
        if let user {
            var c = XdrWriter()
            c.u32(0); c.bytes(Data("mac".utf8)); c.u32(user); c.u32(20); c.u32(0)
            w.u32(1); w.bytes(c.data)
        } else {
            w.u32(0); w.u32(0)
        }
        w.u32(0); w.u32(0)
        body(&w)
        let got = Box()
        #expect(answers.answer(w.data) { got.data = $0 })
        var r = XdrReader(got.data)
        #expect(try (0..<6).map { _ in try r.u32() } == [9, 1, 0, 0, 0, 0])
        return (try r.u32(), got.data)
    }

    private func handle(_ id: UInt64) -> Data {
        var w = XdrWriter()
        w.u64(7); w.u64(id)
        return w.data
    }

    private func has(_ d: Data, _ s: String) -> Bool { d.range(of: Data(s.utf8)) != nil }

    @Test func onlyThisUserAndMacOSItselfMount() throws {
        for (user, status) in [(501, 0), (0, 0), (502, 13), (nil, 13)] as [(UInt32?, UInt32)] {
            let a = try ask(user, NfsAnswers.mount, 1) { $0.bytes(Data("/".utf8)) }
            #expect(a.status == status && (a.all.range(of: handle(NfsAnswers.root)) != nil) == (status == 0), "\(String(describing: user))")
            #expect(!has(a.all, "secret"))
        }
    }

    /// Root may ask about a name that it knows, and learns none.
    @Test func onlyThisUserSeesNamesAndContents() throws {
        for user in [501, 0, 502, nil] as [UInt32?] {
            let mine = user == 501, known = mine || user == 0, who = "\(String(describing: user))"
            for plus in [false, true] {
                let list = try ask(user, NfsAnswers.nfs, plus ? 17 : 16) { $0.bytes(handle(1)); $0.u64(0); $0.u64(0); $0.u32(4096); if plus { $0.u32(8192) } }
                #expect((list.status == 0) == mine && has(list.all, "secret name") == mine, "\(who)")
            }
            let wrong = try ask(user, NfsAnswers.nfs, 3) { $0.bytes(handle(1)); $0.bytes(Data("other name".utf8)) }
            #expect(wrong.status != 0 && !has(wrong.all, "secret"), "\(who)")
            let look = try ask(user, NfsAnswers.nfs, 3) { $0.bytes(handle(1)); $0.bytes(Data("secret name".utf8)) }
            #expect((look.status == 0) == known && (look.all.range(of: handle(2)) != nil) == known, "\(who)")
            let read = try ask(user, NfsAnswers.nfs, 6) { $0.bytes(handle(2)); $0.u64(0); $0.u32(100) }
            #expect((read.status == 0) == mine && has(read.all, "inside") == mine, "\(who)")
            // The mount itself needs the top folder's attributes. A file's are for this user, and for the helper that Finder uses.
            #expect(try ask(user, NfsAnswers.nfs, 1) { $0.bytes(handle(1)) }.status == 0, "\(who)")
            #expect(try (ask(user, NfsAnswers.nfs, 1) { $0.bytes(handle(2)) }.status == 0) == known, "\(who)")
        }
    }

    @Test func nothingCanBeChanged() throws {
        for procedure in [2, 7, 8, 9, 10, 11, 12, 13, 14, 15, 21] as [UInt32] {
            #expect(try ask(501, NfsAnswers.nfs, procedure) { $0.bytes(handle(1)) }.status == NfsStatus.readOnly.rawValue, "\(procedure)")
        }
    }
}
