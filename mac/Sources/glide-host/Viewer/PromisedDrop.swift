import AppKit
import GlideCore

/// Asks the programs that dropped files come from to write them into a folder (`DropFolder`).
/// Main thread only, like the session window it belongs to.
final class PromisedDrop {
    typealias Done = (Result<(urls: [URL], folder: DropFolder), FileFailure>) -> Void

    /// Photos may first have to download a picture, which nothing here can see.
    private static let patience: TimeInterval = 5 * 60
    private static var running: [ObjectIdentifier: PromisedDrop] = [:]

    private let folder: DropFolder
    private weak var session: AnyObject?
    private var files: PromisedFiles
    private let done: Done
    private let queue = OperationQueue()
    private var timer: Timer?

    static func isBusy(_ session: AnyObject) -> Bool { running.values.contains { $0.session === session } }

    /// What is still being fetched for this session window is not wanted any more: `done` won't run.
    /// True if there was something.
    @discardableResult
    static func cancel(_ session: AnyObject) -> Bool {
        let mine = running.filter { $0.value.session === session }
        mine.values.forEach { $0.timer?.invalidate() }
        mine.keys.forEach { running[$0] = nil }
        return !mine.isEmpty
    }

    /// Only while the drop is handled. `done` runs once, later.
    static func receive(_ from: [NSFilePromiseReceiver], for session: AnyObject, done: @escaping Done) {
        do {
            let folder = try DropFolder()
            let parts = try from.indices.map { try folder.part($0) }
            let d = PromisedDrop(folder, session, sources: from.count, done)
            running[ObjectIdentifier(d)] = d
            d.ask(from, parts)
        } catch {
            done(.failure(error as? FileFailure ?? FileFailure(FileStatus.io, error.localizedDescription)))
        }
    }

    private init(_ folder: DropFolder, _ session: AnyObject, sources: Int, _ done: @escaping Done) {
        self.folder = folder; self.session = session; self.done = done
        files = PromisedFiles(sources: sources)
        queue.qualityOfService = .userInitiated
    }

    private func ask(_ from: [NSFilePromiseReceiver], _ parts: [URL]) {
        wait()
        for (i, r) in from.enumerated() {
            r.receivePromisedFiles(atDestination: parts[i], options: [:], operationQueue: queue) { url, error in
                let why = error?.localizedDescription
                DispatchQueue.main.async { self.step { $0.arrived(i, url, error: why) } }
            }
            step { $0.asked(i, files: r.fileNames.count) }
        }
    }

    private func step(_ f: (inout PromisedFiles) -> Void) {
        guard Self.running[ObjectIdentifier(self)] != nil else { return }
        f(&files)
        files.complete ? finish(files.failure) : wait()
    }

    private func wait() {
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: Self.patience, repeats: false) { [weak self] _ in
            self?.finish("the program they come from doesn't answer")
        }
    }

    private func finish(_ why: String?) {
        guard Self.running.removeValue(forKey: ObjectIdentifier(self)) != nil else { return }
        timer?.invalidate()
        done(why.map { .failure(FileFailure(FileStatus.io, $0)) } ?? .success((files.urls, folder)))
    }
}
