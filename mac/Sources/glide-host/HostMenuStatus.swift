import Foundation
import GlideCore

/// The menu bar and its accessibility label stay live even with the menu closed.
/// Use only the snapshot here. Reading settings and probing permissions can wait for a click.
extension HostStatus.Snapshot {
    var menuHeadline: String {
        if let v = viewer { return "\(v.cloudUser?.label ?? v.name) is connected" }
        if paused { return "Hosting paused" }
        if let who = pendingApproval { return "\(who) is asking to connect…" }
        if !filesOpen.isEmpty { return "Connected for files only" }
        if serverError != nil { return hostingOn ? "Can’t listen for connections" : "Hosting couldn’t start" }
        if let target = dialTarget {
            if dialDetail == Server.waitingForPairingText { return "Waiting for pairing" }
            return "Connecting to \(target)…"
        }
        return listenPort != nil || away == .ready || managed?.connected == true
            ? "Waiting for a viewer" : "No viewer connected"
    }

    var menuDetail: String? {
        if let error = viewer?.captureError { return "Capture: \(error)" }
        if let error = serverError { return error }
        if paused {
            if let target = dialTarget { return "Glide will try \(target) when you resume" }
            return "New connections are blocked until you resume"
        }
        if viewer != nil { return nil }
        if let target = dialTarget {
            if dialDetail == Server.waitingForPairingText {
                if managed?.pairingAllowed == false { return "Pairing is disabled by your organization" }
                return "Choose Pair New Viewer… to connect to \(target)"
            }
            if !filesOpen.isEmpty || pendingApproval != nil { return "Connecting to \(target)…" }
            if let reason = dialDetail, reason != "connecting" { return "Retrying — \(reason)" }
        }
        if let port = listenPort {
            return tailscaleOnly ? "Listening on Tailscale port \(port)" : "Listening on port \(port)"
        }
        return nil
    }

    var menuToolTip: String {
        var lines = ["Glide — \(menuHeadline)"]
        if let visitor = filesOpen.first {
            lines.append(filesOpen.count == 1 ? visitor.looks : "\(visitor.name) and \(filesOpen.count - 1) more are browsing files")
        }
        if let detail = menuDetail { lines.append(detail) }
        return lines.joined(separator: "\n")
    }

    var pauseTitle: String {
        if paused { return "Resume Hosting" }
        if viewer != nil || !filesOpen.isEmpty { return "Disconnect All and Pause Hosting" }
        return "Pause Hosting"
    }
}
