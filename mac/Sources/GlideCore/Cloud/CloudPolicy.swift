import Foundation

// What Glide Cloud's settings and a session's permissions mean for the apps (docs/ENTERPRISE.md
// §6.3, §6.4, §7). Pure decisions, applied by glide-host and glide-viewer, checked by
// glide-selftest.

/// The effect of the org settings plus the local managed override on this device.
public struct ManagedPolicy: Equatable, Sendable {
    /// Listen on and dial the LAN port.
    public var lanAllowed: Bool
    /// The LAN pairing window may be opened.
    public var localPairingAllowed: Bool
    /// This app is older than `min_app_version`: no managed sessions.
    public var updateRequired: Bool
    /// The org's `min_app_version` (for the message).
    public var minAppVersion: String?
    /// Report file names in audit events.
    public var auditFileNames: Bool

    /// Settings nil = not enrolled, or not known yet. `managed`: a configuration profile names a
    /// Glide Cloud (valid or not); its org's settings are then unknown and LAN mode stays off until
    /// they arrive (fail closed, ENTERPRISE.md §6.7): deleting or damaging the enrollment file
    /// must not turn LAN mode back on. Unmanaged: only the local override applies.
    public init(settings: OrgSettings?, disableLANMode: Bool, appVersion: String, managed: Bool = false) {
        let s = settings
        lanAllowed = !disableLANMode && (s?.lanMode ?? !managed)
        // Pairing is a LAN feature: without LAN mode there is nothing to pair over.
        localPairingAllowed = lanAllowed && (s?.allowLocalPairing ?? !managed)
        minAppVersion = s?.minAppVersion
        updateRequired = s?.minAppVersion.map { AppVersion.isBelow(appVersion, minimum: $0) } ?? false
        auditFileNames = s?.auditFileNames ?? true
    }

    /// The policy for `config` (its DisableLANMode, an invalid CloudURL, managed or not).
    public init(settings: OrgSettings?, config: ManagedConfig, appVersion: String) {
        self.init(settings: settings, disableLANMode: config.lanForcedOff, appVersion: appVersion, managed: config.isManagedByPolicy)
    }

    /// Why LAN mode is off, for the UI ("Turned off by ORG", or the local setting).
    public static func lanOffReason(settings: OrgSettings?, disableLANMode: Bool, orgName: String?,
                                    managed: Bool = false, cloudURLInvalid: Bool = false) -> String? {
        if disableLANMode { return "turned off by this Mac's managed settings (DisableLANMode)" }
        if cloudURLInvalid { return "turned off: the managed CloudURL setting is invalid" }
        if settings?.lanMode == false { return "turned off by \(orgName ?? "your organization")" }
        if settings == nil, managed { return "off until \(orgName ?? "your organization")'s settings are known" }
        return nil
    }

    public static func lanOffReason(settings: OrgSettings?, config: ManagedConfig, orgName: String?) -> String? {
        lanOffReason(settings: settings, disableLANMode: config.disableLANMode, orgName: orgName,
                     managed: config.isManagedByPolicy, cloudURLInvalid: config.cloudURLInvalid)
    }
}

/// LAN mode enforced where connections are admitted, not only when it is turned off (§7): a LAN
/// connection already accepted by the listener, or a dial already in flight, must not slip in.
public enum LANGate {
    /// A connection may be adopted / authenticated: a managed (relayed) one always, a LAN one only
    /// while LAN mode is on.
    public static func admits(relaySessionId: String?, lanAllowed: Bool) -> Bool {
        relaySessionId != nil || lanAllowed
    }

    /// A dial that just connected is adopted only if it is still the current dial (the target
    /// wasn't changed or stopped meanwhile) and LAN mode is still on.
    public static func adoptsDialed(generation: Int, current: Int, lanAllowed: Bool) -> Bool {
        generation == current && lanAllowed
    }
}

/// The Mac viewer's side of the LAN settings (§6.7, §7). A managed (relayed) session is never
/// affected; a LAN one never pairs while pairing is off and ends at once when LAN mode is off.
public enum ViewerLANGate {
    /// The viewer may ask for (or go along with) a LAN pairing.
    public static func mayPair(managedSession: Bool, policy: ManagedPolicy) -> Bool {
        !managedSession && policy.localPairingAllowed
    }

    /// A LAN session (connecting, pairing or streaming) must end now: LAN mode is off, or it is
    /// pairing while pairing is off.
    public static func mustEnd(managedSession: Bool, pairing: Bool, policy: ManagedPolicy) -> Bool {
        guard !managedSession else { return false }
        return !policy.lanAllowed || (pairing && !policy.localPairingAllowed)
    }
}

/// Dotted numeric versions ("0.3.1", "1.0", "0.4.0-beta.2": the suffix is ignored).
public enum AppVersion {
    /// `1.2.3` (an optional `v`/`V`, a `-…`/`+…` suffix ignored); nil when a part isn't a number
    /// (`latest`, `1.x`): like Windows, such a minimum can't be met.
    public static func components(_ v: String) -> [Int]? {
        let core = v.trimmingCharacters(in: .whitespaces).split(whereSeparator: { $0 == "-" || $0 == "+" || $0 == " " }).first.map(String.init) ?? ""
        let trimmed = core.hasPrefix("v") || core.hasPrefix("V") ? String(core.dropFirst()) : core
        let parts = trimmed.split(separator: ".", omittingEmptySubsequences: false)
        guard !parts.isEmpty else { return nil }
        var out: [Int] = []
        for p in parts {
            guard !p.isEmpty, p.allSatisfy({ $0.isASCII && $0.isNumber }), let n = Int(p) else { return nil }
            out.append(n)
        }
        return out
    }

    /// The org's `min_app_version` isn't met: older, or either version unreadable (fail closed).
    public static func isBelow(_ app: String, minimum: String) -> Bool {
        if minimum.trimmingCharacters(in: .whitespaces).isEmpty { return false }  // no minimum
        guard components(app) != nil, components(minimum) != nil else { return true }
        return compare(app, minimum) < 0
    }

    /// -1, 0 or 1 (an unreadable version counts as 0).
    public static func compare(_ a: String, _ b: String) -> Int {
        let x = components(a) ?? [0], y = components(b) ?? [0]
        for i in 0..<max(x.count, y.count) {
            let p = i < x.count ? x[i] : 0, q = i < y.count ? y[i] : 0
            if p != q { return p < q ? -1 : 1 }
        }
        return 0
    }
}

/// Permission enforcement (§6.3). LAN sessions have no permissions object and are unrestricted;
/// a managed session enforces on both sides what it sends and what it accepts.
public enum ManagedPermissions {
    /// The rules as enforced (same as Windows `Permissions::effective`): view only also stops
    /// everything the viewer would push (clipboard and files toward the host) and security keys.
    public static func effective(_ p: CloudPermissions) -> CloudPermissions {
        guard !p.control else { return p }
        func toViewerOnly(_ d: DataDirection) -> DataDirection { d.toViewerAllowed ? .toViewer : .off }
        return CloudPermissions(control: false, clipboard: toViewerOnly(p.clipboard), files: toViewerOnly(p.files), audio: p.audio,
                                securityKeys: .off)
    }

    /// A file message, either way (same rule as Windows, PROTOCOL.md §6.2): it belongs to a
    /// transfer whose id says who sends the data (the host's ids have bit 31 set), so every
    /// message of a forbidden transfer is refused whichever way it travels — except declines
    /// (FileAnswer with a nonzero status) and FileCancel, which only stop a transfer. FileCaps and
    /// FilePullResult go host → viewer only, FilePull viewer → host only. Pasting copied files uses the
    /// clipboard and sends files: both must allow the way, to the viewer for the host's files (§6.7)
    /// and to the host for the viewer's (§6.8).
    /// "No longer there" and a failed listing give nothing away and always go.
    public static func fileAllowed(_ f: FileMessage, _ perms: CloudPermissions, fromViewer: Bool) -> Bool {
        let p = effective(perms)
        func byTransfer(_ id: UInt32) -> Bool { FileOffers.isHostId(id) ? p.files.toViewerAllowed : p.files.toHostAllowed }
        func copied(_ onViewer: Bool) -> Bool { onViewer ? viewerSendsCopiedFiles(p) : hostSendsCopiedFiles(p) }
        func goesOn(_ id: UInt32) -> Bool {
            id & FileMessage.fetchIdBits == FileMessage.fetchIdBits ? copied(false) : id & FileMessage.fetchIdBits == FileMessage.hostFetchIdBit ? copied(true) : byTransfer(id)
        }
        switch f {
        case .cancel: return true
        case let .answer(id, status, _): return status != 0 || byTransfer(id)
        case let .offer(id, _, _), let .chunk(id, _, _, _), let .end(id, _, _), let .ack(id, _), let .done(id, _): return byTransfer(id)
        case .pull: return fromViewer && p.files.toViewerAllowed
        case let .pullResult(status, _): return !fromViewer && (p.files.toViewerAllowed || status != 0)
        case .caps: return !fromViewer && p.files != .off
        case let .clip(_, items): return copied(fromViewer) || items == 0
        case let .clipListing(_, status, _, _, _): return copied(fromViewer) || status != 0
        case .clipList, .clipFetch: return copied(!fromViewer)  // asks for the other side's files
        // Only the viewer asks, only the host answers (§6.9). The host can always say no. With the number of a fetch it is
        // about a list of copied files, and judged like asking for that.
        case let .resume(id, _, _, _): return fromViewer && goesOn(id)
        case let .resumeAt(id, status, _, _, _): return !fromViewer && (status != 0 || goesOn(id))
        }
    }

    /// May the viewer look through the host's files (§15)? It needs control, and files in at least one direction.
    public static func folders(_ p: CloudPermissions) -> Bool { p.control && p.files != .off }

    /// A message for that, either way (same rule as Windows `Permissions::allows`). The host can always say no.
    public static func folderAllowed(_ m: FolderMessage, _ p: CloudPermissions, fromViewer: Bool) -> Bool {
        switch m {
        case .open: return fromViewer && folders(p)
        case .get: return fromViewer && p.control && p.files.toViewerAllowed
        case .put, .new: return fromViewer && p.control && p.files.toHostAllowed
        case .listing: return !fromViewer && folders(p)
        case let .result(_, status, _, _): return !fromViewer && (status != 0 || folders(p))
        }
    }

    // MARK: Host side

    /// Input (and anything that changes the host) needs `control`.
    public static func hostAcceptsInput(_ p: CloudPermissions) -> Bool { p.control }
    /// Viewer → host clipboard: control and a to-host direction.
    public static func hostAcceptsClipboard(_ p: CloudPermissions) -> Bool { p.control && p.clipboard.toHostAllowed }
    /// Host → viewer clipboard.
    public static func hostSendsClipboard(_ p: CloudPermissions) -> Bool { p.clipboard.toViewerAllowed }
    /// Viewer → host files (the viewer's offers): control and a to-host direction.
    public static func hostAcceptsFiles(_ p: CloudPermissions) -> Bool { p.control && p.files.toHostAllowed }
    /// Host → viewer files (menu, or the viewer's pull of copied files).
    public static func hostSendsFiles(_ p: CloudPermissions) -> Bool { p.files.toViewerAllowed }
    /// Files copied here, pasted on the viewer's PC (PROTOCOL.md §6.7).
    public static func hostSendsCopiedFiles(_ p: CloudPermissions) -> Bool { hostSendsClipboard(p) && hostSendsFiles(p) }
    /// Files copied on the viewer's computer, pasted on the host (PROTOCOL.md §6.8).
    public static func viewerSendsCopiedFiles(_ p: CloudPermissions) -> Bool { hostAcceptsClipboard(p) && hostAcceptsFiles(p) }
    public static func hostSendsAudio(_ p: CloudPermissions) -> Bool { p.audio }
    /// Whether the viewer's size may change this Mac's display mode or resolution (switching the
    /// mode, sizing a virtual display). View only (§6.7): the size still drives scaling, nothing
    /// more. nil = LAN session.
    public static func hostAdaptsDisplay(_ p: CloudPermissions?) -> Bool { p?.control ?? true }

    /// Whether the host processes `m` from the viewer. Dropped messages are ignored silently
    /// (file offers are declined by the transfer engine, whose `receive` is off). ReleaseAll is
    /// always accepted: it only lets go of keys. SetDisplayPreference changes this Mac's display
    /// mode, so it needs control.
    public static func hostAccepts(_ m: ClientMessage, _ p: CloudPermissions) -> Bool {
        switch m {
        case .mouseMove, .mouseButton, .mouseWheel, .key, .scroll, .mouseDelta, .keyExtra, .touch, .pen, .setDisplayPreference, .matchDisplay,
             .powerCommand, .privacySwitch:
            return hostAcceptsInput(p)
        case let .pad(m):
            return padAllowed(m, p)
        case .releaseAll:
            return true
        case .clipboard:
            return hostAcceptsClipboard(p)
        case .clipboardSwitch, .clipboardTakes:
            return effective(p).clipboard != .off  // only concerns what this viewer gets and sends
        case let .file(f):
            return hostAcceptsFile(f, p)
        case .audioEnable, .sound(.codec):
            return true  // the host only sends audio when `audio` allows it; muting is harmless
        case .sound:
            return false  // no microphone in a managed session (PROTOCOL.md §14)
        case let .securityKey(k):
            return securityKeyAllowed(k, p, fromViewer: true)
        case let .usb(u):
            return usbAllowed(u)
        case .awayServer:
            return false  // a managed computer is reached through its organization only
        case let .folder(f):
            return folderAllowed(f, p, fromViewer: true)
        case .filesHello:
            return folders(p)
        case .updateHost: return false  // §3.11: the organization updates its computers
        // §9 path messages carry no user data (a relayed session is never offered the path anyway).
        case .hello, .viewSize, .viewSizeOnScreen, .requestKeyframe, .setMode, .ping, .pairConfirm, .latencyEnable, .latencyReport, .selectDisplay, .udp:
            return true
        // §13: what is inside counts.
        case let .stream(s):
            return streamAllowed(s) { hostAccepts($0, p) }
        }
    }

    /// A §13 message from the viewer: what is wrapped follows the same rules as a plain message.
    private static func streamAllowed(_ m: StreamMessage, _ plain: (ClientMessage) -> Bool) -> Bool {
        guard case let .data(_, inner) = m else { return true }
        guard let message = try? ClientMessage.decode(inner) else { return false }
        // Never one in another, so this goes no deeper.
        if case .stream = message { return false }
        return plain(message)
    }

    /// A §7 message, either way (same rule as Windows `Permissions::allows`, PROTOCOL.md §7.7):
    /// nothing unless the grant allows some kind (never in view only). SkCaps and SkOpen only from
    /// the host and only for granted kinds (SkCaps{0}, withdrawing, always passes); SkEnable only
    /// from the viewer, and only SkEnable{0} when nothing is granted; channel data and acks need
    /// some granted kind; SkClose always passes (it only ends a channel). Which channel is which
    /// kind is the channel owner's check.
    public static func securityKeyAllowed(_ m: SecurityKeyMessage, _ perms: CloudPermissions, fromViewer: Bool) -> Bool {
        let granted = effective(perms).securityKeys.kinds
        switch m {
        case let .caps(kinds): return !fromViewer && kinds & ~granted == 0
        case let .enable(kinds): return fromViewer && (granted != 0 || kinds == 0)
        case let .open(_, kind, _): return !fromViewer && granted & SecurityKeyMessage.kindBit(kind) != 0
        case .data, .ack: return granted != 0
        case .close: return true
        }
    }

    /// A §11 message, either way: controllers follow `control`. PadDetach only ends something, and always passes.
    public static func padAllowed(_ m: PadMessage, _ p: CloudPermissions) -> Bool {
        if case .detach = m { return true }
        return p.control
    }

    /// A §8 message, either way (PROTOCOL.md §8.6). This build parses no grant `usb` object yet
    /// (a Glide Cloud session gets no USB until the `session.usb` audit events exist), so nothing
    /// is allowed: only UsbDetach, and a UsbCaps that withdraws (speeds 0), pass.
    public static func usbAllowed(_ m: USBMessage) -> Bool {
        switch m {
        case let .caps(speeds, _, _): return speeds == 0
        case .detach: return true
        case .attach, .data, .ack: return false
        }
    }

    /// File messages from the viewer (`fileAllowed`).
    public static func hostAcceptsFile(_ f: FileMessage, _ p: CloudPermissions) -> Bool { fileAllowed(f, p, fromViewer: true) }

    /// The host's single send filter (§6.3: each side filters what it sends): what the viewer
    /// would accept. AudioConfig(off) only turns sound off and always goes.
    public static func hostMaySend(_ m: HostMessage, _ p: CloudPermissions) -> Bool {
        if case .audioConfig(.off) = m { return true }
        return viewerAccepts(m, p)
    }

    /// FileCaps flags the host advertises for these permissions (and its own settings).
    /// `copiedFiles`: the viewer can paste them and this Mac syncs its clipboard. `pastes`: the same the other way
    /// round (§6.8). `showFolders`: the switch for the
    /// file window (§15).
    public static func hostFileCapsFlags(_ p: CloudPermissions?, receiveSetting: Bool, copiedFiles: Bool = false, pastes: Bool = false, showFolders: Bool = false) -> UInt32 {
        let p = p ?? .full
        return (receiveSetting && hostAcceptsFiles(p) ? FileMessage.capsReceive : 0) | (hostSendsFiles(p) ? FileMessage.capsSend : 0)
            | (copiedFiles && hostSendsCopiedFiles(p) ? FileMessage.capsClip : 0)
            | (pastes && receiveSetting && viewerSendsCopiedFiles(p) ? FileMessage.capsPaste : 0)
            | (showFolders && folders(p) ? FileMessage.capsFolders : 0)
    }

    // MARK: Viewer side

    /// Whether the viewer may send `m` to the host.
    public static func viewerMaySend(_ m: ClientMessage, _ p: CloudPermissions) -> Bool {
        switch m {
        case .mouseMove, .mouseButton, .mouseWheel, .key, .scroll, .mouseDelta, .keyExtra, .touch, .pen, .setDisplayPreference, .matchDisplay,
             .powerCommand, .privacySwitch:
            return p.control
        case let .pad(m): return padAllowed(m, p)
        case .releaseAll: return true
        case .clipboard: return p.control && p.clipboard.toHostAllowed
        case .clipboardSwitch, .clipboardTakes: return effective(p).clipboard != .off
        case let .file(f): return fileAllowed(f, p, fromViewer: true)
        // No audio: the viewer never asks for it; turning it off is always fine (like Windows).
        case let .audioEnable(on): return p.audio || !on
        case .sound(.codec): return p.audio
        case .sound: return false  // no microphone in a managed session (PROTOCOL.md §14)
        case let .securityKey(k): return securityKeyAllowed(k, p, fromViewer: true)
        case let .usb(u): return usbAllowed(u)
        case .awayServer: return false
        case let .folder(f): return folderAllowed(f, p, fromViewer: true)
        case .filesHello: return folders(p)
        case .updateHost: return false  // §3.11: the organization updates its computers
        // §9 path messages carry no user data (a relayed session is never offered the path anyway).
        case .hello, .viewSize, .viewSizeOnScreen, .requestKeyframe, .setMode, .ping, .pairConfirm, .latencyEnable, .latencyReport, .selectDisplay, .udp:
            return true
        // §13: what is inside counts.
        case let .stream(s):
            return streamAllowed(s) { viewerMaySend($0, p) }
        }
    }

    /// Whether the viewer processes `m` from the host.
    public static func viewerAccepts(_ m: HostMessage, _ p: CloudPermissions) -> Bool {
        switch m {
        case .clipboard: return p.clipboard.toViewerAllowed
        case .clipboardCaps: return effective(p).clipboard != .off  // what the host accepts, too (like Windows)
        case .audioConfig, .audioFrame, .sound(.caps): return p.audio
        case .sound: return false  // no microphone in a managed session (PROTOCOL.md §14)
        case let .file(f): return fileAllowed(f, p, fromViewer: false)
        case let .securityKey(k): return securityKeyAllowed(k, p, fromViewer: false)
        case let .pad(m): return padAllowed(m, p)
        case let .usb(u): return usbAllowed(u)
        case .awayServer: return false
        case let .folder(f): return folderAllowed(f, p, fromViewer: false)
        case .displayMatchResult: return p.control
        case .powerCaps, .powerResult, .privacyState: return p.control  // PROTOCOL.md §12.5
        case .hostApp, .updateState: return false  // §3.11: the organization updates its computers
        case .authResult, .pairReveal, .serverHello, .videoConfig, .sharpLayerConfig, .pong, .videoFrame, .cursorPos, .cursorShape,
             .cursorShapeRef, .frameTiming, .displayInfo, .displayList, .displayChanged, .inputCaps, .textMissing, .hostState, .hostType, .udp, .stream:
            return true
        }
    }

    /// ClientHello caps a viewer may advertise for these permissions (drops what it may not use).
    public static func viewerCaps(_ caps: CodecCaps, _ p: CloudPermissions) -> CodecCaps {
        var c = caps
        c.remove(.secureScreens)  // never in a managed session, even with full control (§10.1)
        c.remove(.microphone)  // never in a managed session (PROTOCOL.md §14)
        func usable(_ d: DataDirection) -> Bool { d.toViewerAllowed || (p.control && d.toHostAllowed) }
        if !usable(p.clipboard) { c.subtract([.clipboard, .clipboardPrivacy, .clipboardSwitch]) }  // the others mean nothing without clipboard
        if !usable(p.files) { c.remove(.files) }
        if !hostSendsCopiedFiles(p) { c.remove(.fileClip) }
        if !viewerSendsCopiedFiles(p) { c.remove(.viewerFileClip) }
        if !p.audio { c.remove(.audioPCM); c.remove(.audioOpus) }
        if !p.control { c.subtract([.gamepads, .pointerInput, .displayMatch]) }
        // Bit 17 only for a granted kind this build implements (PROTOCOL.md §7.2 step 1).
        if effective(p).securityKeys.kinds & SecurityKeyPolicy.implementedKinds == 0 { c.remove(.securityKeys) }
        if !p.control { c.remove(.power) }  // PROTOCOL.md §12.5
        c.remove(.usb)  // no grant allows USB yet (PROTOCOL.md §8.6, `usbAllowed`)
        return c
    }
}

/// How the host answers a `session_offer` (§6.4, §6.7).
public enum OfferDecision: Equatable, Sendable {
    case accept
    /// Show the approval prompt (Decline default, Accept after 1 s, auto-decline after 50 s).
    case prompt
    /// `reason`: "declined", "busy", "timeout" or "policy".
    case decline(String)

    public static let promptTimeout: TimeInterval = 50
    public static let acceptDelay: TimeInterval = 1

    /// - busy: any viewer session (LAN or managed) runs, or another offer is being prompted:
    ///   declined with `busy` without prompting.
    /// - paused: the host refuses connections (menu bar → Pause).
    public static func decide(_ o: SessionOffer, cloudURL: URL, busy: Bool, paused: Bool, updateRequired: Bool, now: Date = Date()) -> OfferDecision {
        if updateRequired { return .decline("policy") }
        guard CloudID.isValid(o.sessionId), let key = Data(hex: o.viewer.publicKey), key.count == 32, o.viewer.publicKey.count == 64,
              !o.ticket.isEmpty, RelayEndpoint.url(o.relayURL, ticket: o.ticket, sessionId: o.sessionId, cloudURL: cloudURL) != nil else {
            return .decline("policy")
        }
        if let exp = CloudTime.parse(o.expiresAt), exp <= now { return .decline("timeout") }
        if paused { return .decline("declined") }
        if busy { return .decline("busy") }
        switch o.approval {
        case .none: return .accept
        case .required: return .prompt
        }
    }

    /// After the prompt: accepted in time and still idle, else the decline reason.
    public static func afterPrompt(accepted: Bool, reason: String, expiresAt: String?, busy: Bool,
                                   paused: Bool = false, updateRequired: Bool = false, now: Date = Date()) -> OfferDecision {
        guard accepted else { return .decline(reason.isEmpty ? "declined" : reason) }
        if let exp = CloudTime.parse(expiresAt), exp <= now { return .decline("timeout") }
        // Re-checked: the host may have paused, or the org raised its minimum, while asking.
        if updateRequired { return .decline("policy") }
        if paused { return .decline("declined") }
        if busy { return .decline("busy") }
        return .accept
    }
}

/// The relay socket URL: `relay_url` + `?ticket=` (§6.2, §6.5, §6.7). It must be exactly
/// `wss://<CloudURL host:port>/v1/relay/<session_id>` (ws only for a loopback development cloud
/// on plain http), with no query, fragment or user info: a ticket is never sent anywhere else.
public enum RelayEndpoint {
    public static func url(_ relayURL: String, ticket: String, sessionId: String, cloudURL: URL) -> URL? {
        guard var c = URLComponents(string: relayURL), let scheme = c.scheme?.lowercased(), let host = c.host?.lowercased(),
              let cloudHost = cloudURL.host?.lowercased(), host == cloudHost, c.user == nil, c.password == nil,
              c.query == nil, c.fragment == nil else { return nil }
        let cloudSecure = cloudURL.scheme?.lowercased() == "https"
        switch scheme {
        case "wss": break
        case "ws" where !cloudSecure && ManagedConfig.isLoopback(host): break
        default: return nil
        }
        guard CloudID.isValid(sessionId), c.percentEncodedPath == "/v1/relay/" + sessionId,
              (c.port ?? defaultPort(scheme)) == (cloudURL.port ?? defaultPort(cloudURL.scheme ?? "")) else { return nil }
        c.queryItems = [URLQueryItem(name: "ticket", value: ticket)]
        // `+` is legal in a query but some servers read it as a space: encode it.
        c.percentEncodedQuery = c.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        return c.url
    }

    static func defaultPort(_ scheme: String) -> Int {
        switch scheme.lowercased() {
        case "https", "wss": return 443
        default: return 80
        }
    }

    /// `https://cloud/v1/hub` → `wss://cloud/v1/hub`.
    public static func webSocketURL(_ cloudURL: URL, path: String) -> URL? {
        guard var c = URLComponents(url: cloudURL, resolvingAgainstBaseURL: false) else { return nil }
        c.scheme = c.scheme?.lowercased() == "https" ? "wss" : "ws"
        c.path = (c.path.hasSuffix("/") ? String(c.path.dropLast()) : c.path) + path
        return c.url
    }
}

/// Exponential backoff with jitter (§6.4: 1 s doubling to 60 s, ±20 %).
public struct CloudBackoff: Sendable {
    public var initial: TimeInterval
    public var max: TimeInterval
    public var jitter: Double
    public private(set) var attempt = 0

    public init(initial: TimeInterval = 1, max: TimeInterval = 60, jitter: Double = 0.2) {
        self.initial = initial; self.max = max; self.jitter = jitter
    }

    /// The next delay; `random` in [0, 1) (injectable for tests).
    public mutating func next(random: Double = Double.random(in: 0..<1)) -> TimeInterval {
        let base = Swift.min(initial * pow(2, Double(Swift.min(attempt, 16))), max)
        attempt += 1
        return base * (1 - jitter + 2 * jitter * random)
    }

    public mutating func reset() { attempt = 0 }
}

/// The host's approval prompt text (§6.4, §6.7): it names the user (and email), says "see and
/// control" or "see (view only)" according to `permissions.control`, and shows only cleaned
/// names (CloudText).
public enum ApprovalText {
    /// Fixed text first; who asks goes on its own labelled lines in `body`, so a name can't pass
    /// itself off as the label format ("IT (it@corp.com)") or push the warning out of view.
    public static func title(_ o: SessionOffer) -> String {
        "Someone from your organization asks to \(access(o.permissions)). Allow?"
    }

    /// "see and control this Mac" / "see this Mac (view only)".
    public static func access(_ p: CloudPermissions) -> String {
        p.control ? "see and control this Mac" : "see this Mac (view only)"
    }

    public static func body(_ o: SessionOffer, orgName: String?) -> String {
        let viewer = CloudText.name(o.viewer.name, fallback: "unnamed viewer")
        let org = CloudText.name(orgName ?? "", fallback: "your organization")
        let name = CloudText.clean(o.user.name, max: 32)
        let email = CloudText.email(o.user.email, max: 48)
        var who: [String] = []
        if !name.isEmpty { who.append("Name: \(name)") }
        if !email.isEmpty { who.append("Email: \(email)") }
        if who.isEmpty { who.append("Name: \(CloudUser.unknownLabel)") }
        who.append("From: “\(viewer)” through \(org)'s Glide Cloud")
        return [who.joined(separator: "\n"),
                "They asked to \(access(o.permissions)). Allowed: \(o.permissions.summary).",
                "You can end the session at any time from the Glide menu. If you didn't expect this, click Decline."]
            .joined(separator: "\n\n")
    }
}
