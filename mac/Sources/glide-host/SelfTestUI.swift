import AppKit
import GlideCore

/// `glide-host --selftest-ui [--out DIR]`: builds the status menu offscreen for each host state,
/// prints it, writes the menu-bar icons as PNGs, and prints what the display-mode policy would pick
/// on this Mac for common viewers. Read-only: no capture, no network, no display changes, no writes
/// to host.json.
func runSelfTestUI(outDir: String?) -> Never {
    _ = NSApplication.shared
    var failures = 0
    func check(_ ok: Bool, _ what: String) { print("  \(ok ? "ok  " : "FAIL") \(what)"); if !ok { failures += 1 } }
    do { try logRotationSelfTest(check: check) }
    catch { check(false, "log rotation: \(error)") }

    let dm = DisplayModeController.shared
    dm.loadSettings()
    let modes = dm.modes().map(\.info)
    let cur = dm.currentMode()
    print("display \(dm.displayID): current \(cur.map { "\($0)" } ?? "?"), \(modes.count) usable modes; policy \(dm.settings.preference.rawValue), 4K \(dm.settings.highDPIChoice.rawValue)")
    for (w, h) in [(2560, 1440), (3840, 2160), (1920, 1080), (3440, 1440), (5120, 2880)] {
        var line = "  viewer \(w)x\(h):"
        for p in [DisplayModePreference.automatic, .crisp, .smooth, .retina] {
            let m = DisplayModePolicy.choose(preference: p, viewerW: w, viewerH: h, modes: modes, current: cur, highDPIChoice: dm.settings.highDPIChoice)
            line += "  \(p.rawValue)=\(m.map { "\($0)" } ?? "-")"
        }
        print(line)
    }

    let vd = VirtualDisplayManager.shared
    vd.loadConfig()
    let physical = VirtualDisplayManager.physicalDisplays(excluding: nil)
    print("virtual display: \(vd.active ? "on" : "off") (with a physical display: \(vd.config.monitorMode.rawValue), \(vd.config.alwaysOn ? "always" : "per session")), API \(VirtualDisplayManager.unavailableReason.map { "UNAVAILABLE: \($0)" } ?? "available"), \(physical.count) other display(s); would use:")
    for (w, h, hz) in [(2560, 1440, 144), (3840, 2160, 120), (1920, 1080, 60), (3440, 1440, 0)] {
        let p = VirtualDisplayPlan.make(viewerW: w, viewerH: h, preference: dm.settings.preference, highDPIChoice: dm.settings.highDPIChoice, refreshRate: vd.config.refreshRate(viewerHz: hz))
        print("  viewer \(w)x\(h)@\(hz == 0 ? "?" : "\(hz)") Hz: \(p.map { "\($0)" } ?? "-")")
    }
    check(VirtualDisplayConfig().isEnabled && VirtualDisplayConfig().monitorMode == .stream
          && VirtualDisplayMonitorMode.allCases == [.stream, .extend]
          && VirtualDisplayConfig(whenMonitorAttached: "mirror").monitorMode == .stream,
          "virtual display on by default, only when headless: physical displays are streamed as they are, never mirrored")
    check(StatusMenu.monitorModeTitle(.stream) == "Use physical displays (virtual display only when headless)"
          && StatusMenu.monitorModeTitle(.extend) == "Add an extra virtual display alongside physical displays"
          && StatusMenu.automaticDescription == "Keep physical displays untouched; size virtual displays to the viewer.",
          "menu and Settings describe the physical-display choices and Automatic")

    var invoked = ""
    let menu = StatusMenu(actions: .init(
        disconnect: { invoked = "disconnect \($0)" },
        setPaused: { invoked = $0 ? "pause" : "resume" },
        openPairing: { invoked = "pair" },
        cancelPairing: { invoked = "cancel pairing" },
        endFiles: { invoked = "end files \($0)" },
        connectNow: { invoked = "connect \($0)" },
        stopDialing: { invoked = "stop" }), showStatusItem: false)
    menu.savedConnect = { "desktop.local" }
    func choose(_ title: String, _ expected: String) {
        invoked = ""
        if let index = menu.menu.items.firstIndex(where: { !$0.isHidden && $0.isEnabled && $0.title == title }) {
            menu.menu.performActionForItem(at: index)
        }
        check(invoked == expected, "\(title) invokes \(expected)")
    }
    let dir = outDir.map { URL(fileURLWithPath: $0, isDirectory: true) }
    if let dir { try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true) }

    let viewer = HostStatus.Viewer(sessionId: 7, name: "DESKTOP-TEST", address: "192.168.10.20", viewW: 2560, viewH: 1440,
                                   video: VideoConfig(width: 2560, height: 1440, codec: .hevc, chroma: .yuv420, scale: 1),
                                   hybrid: true, captureError: nil, fps: 58.4, mbps: 12.3, encodeMs: 7.9, captureMs: 4.2,
                                   latency: LatencyReport(samples: 100, flags: 1, hostUs: 12_000, networkUs: 1_000, queueUs: 100, decodeUs: 1_500,
                                                          renderUs: 300, scanoutUs: 6_900, totalUs: 27_400, groundTruthUs: timingUnknown),
                                   statsAt: Date())
    HostStatus.shared.update { $0.viewer = viewer }
    HostStatus.shared.viewerLatency(id: viewer.sessionId, nil)
    if let cleared = HostStatus.shared.snapshot.viewer {
        check(cleared.latency == nil && StatusMenu.latencyTitle(cleared) == "Latency: capture→callback 4.2 · encode 7.9 ms",
              "clearing viewer latency removes the glass reading and keeps host timings")
    } else {
        check(false, "clearing viewer latency keeps the viewer")
    }
    let paired = [PairedViewer(name: "DESKTOP-TEST", key: Data(repeating: 0xab, count: 32), paired: Date(timeIntervalSince1970: 1_793_970_309))]
    let states: [(String, (inout HostStatus.Snapshot) -> Void, HostStatus.Phase)] = [
        ("idle", { $0 = .init(); $0.listenPort = 7420 }, .idle),
        ("dialing", { $0 = .init(); $0.dialTarget = "192.168.10.20:7420"; $0.dialDetail = "connection refused" }, .dialing),
        ("connected", { $0 = .init(); $0.dialTarget = "192.168.10.20:7420"; var v = viewer; v.files = true; $0.viewer = v
            $0.transfers = [.init(incoming: true, files: 3, bytes: 12_300_000, items: [URL(fileURLWithPath: "/tmp")], ok: true, text: nil, date: Date()),
                            .init(incoming: false, files: 0, bytes: 0, items: [], ok: false, text: "Files not sent: the viewer declined (too large)", date: Date())] }, .connected),
        ("error", { $0 = .init(); $0.dialTarget = "192.168.10.20:7420"; var v = viewer; v.captureError = "Screen Recording not granted"; v.video = nil; v.fps = nil; $0.viewer = v }, .error),
        ("paused", { $0 = .init(); $0.dialTarget = "192.168.10.20:7420"; $0.paused = true }, .paused),
        ("files", { $0 = .init(); $0.filesOpen = [.init(id: 8, key: Data(), name: "LAPTOP")] }, .connected),
        ("managed", { $0 = .init(); $0.managed = .init(summary: "Managed by Example", lanAllowed: false, pairingAllowed: false)
            var v = viewer; v.cloudUser = .init(id: "1", email: "", name: "Sam"); v.permissions = .some(.none); $0.viewer = v }, .connected),
        ("pairing-open", { $0 = .init(); $0.dialTarget = "192.168.10.20:7420"; $0.pairingUntil = Date().addingTimeInterval(100); $0.hostFingerprint = "eed3 85a2 4ef7 976a" }, .dialing),
        ("pairing-code", { $0 = .init(); $0.dialTarget = "192.168.10.20:7420"; $0.pairingUntil = Date().addingTimeInterval(80); $0.pairingWith = "DESKTOP-NEW" }, .dialing),
        ("rejected", { $0 = .init(); $0.listenPort = 7420; $0.pairedViewers = paired; $0.hostFingerprint = "eed3 85a2 4ef7 976a"
            $0.note = .init(text: "Rejected unknown viewer “EVIL” (192.168.10.9)", at: Date(), warning: true, count: 3) }, .idle),
    ]
    for (name, set, phase) in states {
        HostStatus.shared.update { set(&$0); $0.hostingOn = true }
        menu.refresh(force: true)
        print("\n[\(name)]")
        print(menu.dump())
        check(HostStatus.shared.snapshot.phase == phase, "\(name): phase \(phase.rawValue)")
        let icon = StatusMenu.icon(for: phase)
        check(icon != nil, "\(name): icon")
        if let icon, let dir, let tiff = icon.tiffRepresentation, let rep = NSBitmapImageRep(data: tiff),
           let png = rep.representation(using: .png, properties: [:]) {
            try? png.write(to: dir.appendingPathComponent("icon-\(name).png"))
        }
        let titles = menu.menu.items.filter { !$0.isHidden }.map(\.title)
        check(titles.contains { $0.hasPrefix("Display Mode") } && titles.contains("Open Log") && titles.contains { $0.hasPrefix("Paired Viewers") }, "\(name): core items present")
        check(!titles.contains { $0.localizedCaseInsensitiveContains("password") }, "\(name): no password items (security v2)")
        check(titles.contains("Open Glide") && titles.contains("Allow This Computer to Be Controlled") && titles.contains("Quit Glide"), "\(name): one-app items (Open Glide, the switch, Quit Glide)")
        if name == "idle" {
            check(!titles.contains("Connection Details") && !titles.contains("Send Files to Viewer…")
                  && !titles.contains { $0.hasPrefix("Disconnect") }, "idle: no viewer controls")
            choose("Connect to desktop.local", "connect desktop.local")
            choose("Pause Hosting", "pause")
            choose("Pair New Viewer…", "pair")
        }
        if name == "dialing" { choose("Stop Connecting to 192.168.10.20:7420", "stop") }
        if name == "pairing-open" {
            let cancel = titles.first { $0.hasPrefix("Cancel Pairing (1:") && $0.hasSuffix(" left)") }
            check(cancel != nil, "pairing-open: countdown + cancel")
            // A click just as the window expires must never start a new pairing window.
            HostStatus.shared.update { $0.pairingUntil = nil }
            if let cancel { choose(cancel, "cancel pairing") }
        }
        if name == "pairing-code" { check(titles.contains("Pairing with “DESKTOP-NEW” — compare the code…"), "pairing-code: waiting for confirmation") }
        if name == "rejected" {
            check(titles.contains { $0.hasPrefix("⚠︎ Rejected unknown viewer “EVIL” (192.168.10.9) (×3)") }, "rejected: note row")
            check(titles.contains("Paired Viewers (1)"), "rejected: paired count")
            let sub = menu.menu.items.first { $0.title == "Paired Viewers (1)" }?.submenu
            check(sub?.items.first?.title == "DESKTOP-TEST — paired 2026-11-06", "rejected: viewer row")
            check(sub?.items.first?.submenu?.items.contains { $0.title == "Unpair…" } == true, "rejected: unpair item")
            check(sub?.items.last?.title == "This Mac's key: eed3 85a2 4ef7 976a", "rejected: host key row")
        }
        let details = menu.menu.items.first { !$0.isHidden && $0.title == "Connection Details" }?.submenu?.items.filter { !$0.isHidden }.map(\.title) ?? []
        if name == "connected" {
            check(titles.first == "DESKTOP-TEST is connected" && titles.contains("192.168.10.20"), "connected: viewer and address")
            check(details.contains { $0.contains("58 fps") && $0.contains("12.3 Mbps") && $0.contains("encode 7.9 ms") }, "connected: stats row")
            choose("Disconnect “DESKTOP-TEST”", "disconnect 7")
            choose("Stop Auto-Connect to 192.168.10.20:7420", "stop")
            choose("Disconnect All and Pause Hosting", "pause")
            check(titles.contains("Send Files to Viewer…"), "connected: send files available")
            let recent = menu.menu.items.first { $0.title == "Recent Transfers" }?.submenu?.items.map(\.title) ?? []
            check(recent.first?.hasPrefix("Received 3 files · 12 MB") == true && recent.contains("Open Received Files Folder"), "connected: recent transfers \(recent)")
            check(details.contains("Latency: capture→callback 4.2 · encode 7.9 · glass ~27 ms"), "connected: latency row")
        }
        if name == "error" {
            check(titles.contains("Capture: Screen Recording not granted") && details.contains("Screen capture unavailable")
                  && !details.contains { $0.hasPrefix("Latency:") }, "capture failure: show reason and hide stale readings")
            choose("Disconnect “DESKTOP-TEST”", "disconnect 7")
        }
        if name == "paused" {
            choose("Resume Hosting", "resume")
            choose("Stop Auto-Connect to 192.168.10.20:7420", "stop")
            check(menu.menu.items.first { $0.title == "Pair New Viewer…" }?.isEnabled == false, "paused: pairing disabled")
        }
        if name == "files" {
            check(titles.contains("LAPTOP is looking at files on this computer") && !titles.contains("Connection Details"), "files: sign without screen controls")
            choose("Disconnect “LAPTOP” from Files", "end files 8")
        }
        if name == "managed" {
            check(titles.first == "Sam is connected" && titles.contains("Via Glide Cloud: View only"), "managed: identity and permissions")
            check(!titles.contains("Connect to desktop.local") && !titles.contains("Send Files to Viewer…"), "managed: restricted controls absent")
            check(menu.menu.items.first { $0.title.hasPrefix("Pair New Viewer…") }?.isEnabled == false, "managed: pairing disabled by policy")
            choose("End Session", "disconnect 7")
        }
    }
    // The pairing alert (built, not shown).
    let alert = PairingController.makeAlert(name: "DESKTOP-NEW", fingerprint: "aaa8 fff7 03b5 0b22", address: "192.168.10.20", code: 973_429)
    check(alert.messageText == "A device at 192.168.10.20 asks to control this Mac" && !alert.messageText.contains("DESKTOP-NEW")
          && alert.informativeText.contains("Its name: DESKTOP-NEW\n") && alert.buttons.map(\.title) == ["Cancel", "Codes Match — Pair"], "pairing alert: title + buttons")
    check((alert.accessoryView as? NSTextField)?.stringValue == "973 429", "pairing alert: code shown as 973 429")
    alert.layout()
    let cancelButton = alert.buttons[PairingController.cancelIndex], confirmButton = alert.buttons[PairingController.confirmIndex]
    check(cancelButton.title == "Cancel" && cancelButton.keyEquivalent == "\r", "pairing alert: Return = Cancel (the default button)")
    check(confirmButton.keyEquivalent.isEmpty, "pairing alert: no key equivalent on confirm")
    check(!confirmButton.isEnabled, "pairing alert: confirm disabled until armed (\(PairingController.confirmDelay) s after showing)")
    check(alert.window.initialFirstResponder === cancelButton, "pairing alert: focus starts on Cancel")
    if let d = ProcessInfo.processInfo.environment["GLIDE_HOST_CONFIG_DIR"], !d.isEmpty {
        // A test instance must never append to (or rotate) the installed host's log.
        check(HostLog.standardURL.deletingLastPathComponent().standardizedFileURL == URL(fileURLWithPath: d, isDirectory: true).standardizedFileURL,
              "log: $GLIDE_HOST_CONFIG_DIR set -> the standard log is in that folder, not ~/Library/Logs")
    }
    print("log file: \(StatusMenu.logURL().path)")
    print(failures == 0 ? "UI SELFTEST PASSED" : "\(failures) UI FAILURE(S)")
    exit(failures == 0 ? 0 : 1)
}

private func logRotationSelfTest(check: (Bool, String) -> Void) throws {
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("glide-log-selftest-\(UUID().uuidString)", isDirectory: true)
    try fm.createDirectory(at: dir, withIntermediateDirectories: false)
    defer { try? fm.removeItem(at: dir) }
    let file = dir.appendingPathComponent("glide-host.log")
    let archive = file.appendingPathExtension("1")
    let original = Data("original".utf8)
    try original.write(to: file)
    let stderr = open(file.path, O_WRONLY | O_APPEND)
    guard stderr >= 0 else { throw POSIXError(.EIO) }
    defer { close(stderr) }
    let stdout = dup(stderr)
    guard stdout >= 0 else { throw POSIXError(.EIO) }
    defer { close(stdout) }

    check(!HostLog.rotateIfNeeded(file, maxBytes: original.count + 1, stderr: stderr, stdout: stdout) &&
          !fm.fileExists(atPath: archive.path), "log rotation leaves a small log in place")
    check(HostLog.rotateIfNeeded(file, maxBytes: original.count, stderr: stderr, stdout: stdout), "log rotates at the size limit")
    let archived = try Data(contentsOf: archive)
    check(archived == original, "rotation preserves the previous log")

    let errorOutput = Data("stderr".utf8), standardOutput = Data("stdout".utf8)
    try FileHandle(fileDescriptor: stderr).write(contentsOf: errorOutput)
    try FileHandle(fileDescriptor: stdout).write(contentsOf: standardOutput)
    let rotated = try Data(contentsOf: file)
    check(rotated == errorOutput + standardOutput, "both streams write into the new log")
    check(HostLog.rotateIfNeeded(file, maxBytes: rotated.count, stderr: stderr, stdout: stdout), "log rotates again during the same run")
    let archivedAgain = try Data(contentsOf: archive)
    check(archivedAgain == rotated, "repeat rotation keeps only the newest archive")
}
