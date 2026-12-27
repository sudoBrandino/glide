import Combine
import CoreTransferable
import GlideCore
import GlideKit
import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// What Glide shows about files over a session.
enum FilesPage: Identifiable, Equatable {
    case folders, received, share([URL])
    var id: String {
        switch self {
        case .folders: return "folders"
        case .received: return "received"
        case .share: return "share"
        }
    }
}

/// Where to pick from what is sent.
enum FilesPick { case files, photos }

/// What the system's paste button hands over. Text comes first, as on the other computers.
struct Pasted: Transferable {
    var text: String?
    /// As it was copied: PNG, JPEG, HEIC, …
    var image: Data?

    static var transferRepresentation: some TransferRepresentation {
        ProxyRepresentation(importing: { (s: String) in Pasted(text: s) })
        DataRepresentation(importedContentType: .png) { Pasted(image: $0) }
        DataRepresentation(importedContentType: .jpeg) { Pasted(image: $0) }
        DataRepresentation(importedContentType: .heic) { Pasted(image: $0) }
        DataRepresentation(importedContentType: .image) { Pasted(image: $0) }
    }
}

/// A photo or video of the library, as it is there. iOS deletes its file as soon as this has been made.
private struct PickedMedia: Transferable {
    var url: URL
    var held: DropFolder

    init(_ file: URL) throws {
        held = try DropFolder()
        url = held.url.appendingPathComponent(file.lastPathComponent)
        try FileManager.default.copyItem(at: file, to: url)
    }

    static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(importedContentType: .movie) { try PickedMedia($0.file) }
        FileRepresentation(importedContentType: .image) { try PickedMedia($0.file) }
    }
}

/// The other computer's folders, for SwiftUI.
@MainActor
final class FolderModel: ObservableObject {
    let browser: FileBrowser
    @Published var note: String?

    init(peer: String) {
        browser = FileBrowser(peer: peer)
        browser.onChange = { [weak self] in self?.objectWillChange.send() }
        browser.onNote = { [weak self] in self?.note = $0 }
    }
}

/// Files that are copied before they are sent. Setting `isOver` ends that.
final class Preparation: @unchecked Sendable {
    private let lock = NSLock()
    private var over = false
    var isOver: Bool {
        get { lock.withLock { over } }
        set { lock.withLock { over = newValue } }
    }
}

extension SessionModel {
    /// A sheet or a picker is over the picture: the keys belong to it.
    var isCovered: Bool { showsHelp || filesPage != nil || filesPick != nil }

    /// What the transfers do now, for the line with Cancel.
    var transfer: String? {
        if let p = preparing { return p.words }
        guard state.phase == .streaming, let f = state.files, f.busy else { return nil }
        return f.progress ?? "Files are about to go on…"
    }

    func cancelTransfer() {
        if let p = preparing {
            p.work.isOver = true
            preparing = nil
        }
        link.cancelFiles()
    }

    /// `into`: the folder there, as it was when the person chose. It has a number on that connection only.
    func send(_ picked: [URL], into: ((UInt32) -> Void)? = nil) {
        guard !picked.isEmpty else { return }
        prepare(picked.count, into: into) { try OutgoingFiles.hold(picked, cancelled: $0) }
    }

    func send(_ picked: [PhotosPickerItem], into: ((UInt32) -> Void)? = nil) {
        guard !picked.isEmpty else { return }
        prepare(picked.count, into: into) { cancelled in
            var all: [PickedMedia] = []
            for p in picked {
                if cancelled() { return nil }
                guard let m = try await p.loadTransferable(type: PickedMedia.self) else { throw OutgoingFiles.Missing() }
                all.append(m)
            }
            // One folder for all of them; `all` keeps their own until then.
            return try withExtendedLifetime(all) { try OutgoingFiles.hold(all.map(\.url), cancelled: cancelled) }
        }
    }

    private func prepare(_ n: Int, into: ((UInt32) -> Void)?, _ hold: @escaping (@escaping () -> Bool) async throws -> OutgoingFiles.Held?) {
        guard preparing == nil else { say("Other files are being prepared. Try again in a moment."); return }
        let work = Preparation(), connection = connections
        preparing = (n == 1 ? "Preparing the file…" : "Preparing \(n) files…", work)
        Task.detached(priority: .userInitiated) { [weak self] in
            let r: Result<OutgoingFiles.Held?, Error>
            do { r = .success(try await hold { work.isOver }) } catch { r = .failure(error) }
            await self?.prepared(r, work, into: into, connection)
        }
    }

    private func prepared(_ r: Result<OutgoingFiles.Held?, Error>, _ work: Preparation, into: ((UInt32) -> Void)?, _ connection: Int) {
        // Cancelled, or the session is over.
        guard preparing?.work === work, !work.isOver else { return }
        preparing = nil
        switch r {
        case let .failure(e): say((e as? OutgoingFiles.Unreadable)?.description ?? OutgoingFiles.Missing().description, seconds: 6)
        case .success(nil): break
        case let .success(held?):
            if into != nil, connection != connections || state.phase != .streaming {
                say("The connection was lost meanwhile, so nothing was sent.", seconds: 6)
                return
            }
            link.sendFiles(held.urls, held: held.folder, into: into)
        }
    }
}

/// The system's pickers for files and photos. `chosen` runs when the person has picked something.
struct FilePickers: ViewModifier {
    @Binding var pick: FilesPick?
    var files: ([URL]) -> Void
    var photos: ([PhotosPickerItem]) -> Void
    @State private var picked: [PhotosPickerItem] = []

    private func shows(_ p: FilesPick) -> Binding<Bool> { Binding(get: { pick == p }, set: { if !$0, pick == p { pick = nil } }) }

    func body(content: Content) -> some View {
        content
            .fileImporter(isPresented: shows(.files), allowedContentTypes: [.item, .folder], allowsMultipleSelection: true) { r in
                pick = nil
                if case let .success(urls) = r { files(urls) }
            }
            .photosPicker(isPresented: shows(.photos), selection: $picked, matching: .any(of: [.images, .videos]), preferredItemEncoding: .current)
            .onChange(of: picked) { _, p in
                guard !p.isEmpty else { return }
                picked = []
                photos(p)
            }
    }
}
