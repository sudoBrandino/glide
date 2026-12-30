import AppKit
import AVFoundation
import CoreMedia
import CoreVideo
import GlideCore

/// What the video view reports (main thread).
protocol VideoViewInput: AnyObject {
    /// Pointer moved: normalized over the drawn video (PROTOCOL.md §3).
    func pointerMoved(x: Float, y: Float)
    /// A button is held and the pointer is at `p` (view points, y down), maybe outside the picture. True:
    /// it was over another display's picture, and is dealt with (§13).
    func pointerDragged(to p: NSPoint) -> Bool
    /// The session has several windows and the keyboard is with one of them: the pointer goes from one
    /// to the next without a click, and a click in another one counts at once.
    var sharesPointer: Bool { get }
    /// Relative motion while `pointerLocked`, in counts of the mouse (y down).
    func pointerMovedBy(dx: Double, dy: Double)
    func mouseButton(_ button: UInt8, down: Bool)
    /// The pen of a graphics tablet over the video, positioned as in `pointerMoved`. False: it counts as a mouse.
    func pen(_ p: PenState, onControls: Bool) -> Bool
    /// It left the tablet or the view.
    func penLeft()
    func scrolled(dx: Double, dy: Double, precise: Bool)
    /// A click while the keyboard is released (⌃⌥⇧K): true if it took the keyboard back, and
    /// the click is not sent to the PC.
    func clickToCapture() -> Bool
    /// The pointer is at `p` (view points, y down; nil: it left the view), before anything is sent.
    /// `dragging`: a mouse button is down. True: it is on the session's own controls, and the PC
    /// doesn't see it.
    func pointerSeen(at p: NSPoint?, dragging: Bool) -> Bool
    /// `p` is on the session's own controls: the arrow pointer, not the PC's.
    func isOverControls(_ p: NSPoint) -> Bool
    /// Files are dragged over the video: whether they can be dropped.
    func filesDragged(count: Int) -> Bool
    func filesDropped(_ urls: [URL])
    /// The same for files that the program they come from writes once it is asked.
    func promisesDropped(_ from: [NSFilePromiseReceiver])
}

/// Shows decoded frames (AVSampleBufferDisplayLayer, on whole pixels: `PointerMath.videoRect`) and
/// turns mouse events into normalized host coordinates. y grows downward (flipped).
final class VideoView: NSView {
    weak var input: VideoViewInput?
    /// Encoded video size (pixels); zero until the first VideoConfig.
    var videoSize = CGSize.zero { didSet { placeVideo() } }
    /// Forward mouse events (connected and streaming).
    var active = false { didSet { updateCursorImage() } }

    /// The files being dragged over the video can be dropped.
    private var dropAllowed = false
    private var hostShape: ViewerCursorCache.Shape?
    private var hostCursorVisible = true
    private var cursor: NSCursor = .arrow
    private static let blankCursor: NSCursor = {
        let img = NSImage(size: NSSize(width: 4, height: 4), flipped: false) { _ in true }
        return NSCursor(image: img, hotSpot: .zero)
    }()

    private let sampleLayer: AVSampleBufferDisplayLayer = {
        let l = AVSampleBufferDisplayLayer()
        // videoRect already fits the aspect ratio to whole pixels. A second fit can
        // inset the image by a fraction of a pixel relative to the pointer.
        l.videoGravity = .resize
        return l
    }()
    private let formatLock = NSLock()
    private var cachedFormat: CMVideoFormatDescription?
    private var streamHasFrame = false
    private var lastFrame: CVPixelBuffer?
    /// Caps re-showing `lastFrame` after layer failures (a frame that itself fails would loop).
    /// Guarded by `formatLock`.
    private var restorePolicy = LayerRestorePolicy()
    /// The last frame of an ended stream is kept on screen under `scrim` (reconnecting). Written
    /// on the main thread with `formatLock` held; `show` reads it under the lock.
    private var dimmed = false
    /// Frames don't lift the scrim (`setDimmed(_:hold:)`).
    private var holdDim = false
    /// Darkens a kept frame behind the session's status card (above the video).
    private let scrim: CALayer = {
        let l = CALayer()
        l.backgroundColor = NSColor.black.withAlphaComponent(0.55).cgColor
        l.opacity = 0
        return l
    }()

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { input?.sharesPointer ?? false }

    var displayLayer: AVSampleBufferDisplayLayer { sampleLayer }

    override init(frame: NSRect) {
        super.init(frame: frame)
        registerForDraggedTypes([.fileURL] + NSFilePromiseReceiver.readableDraggedTypes.map { NSPasteboard.PasteboardType($0) })
        wantsLayer = true
        layerContentsRedrawPolicy = .never
        layer?.addSublayer(sampleLayer)
        layer?.addSublayer(scrim)
        placeVideo()
        NotificationCenter.default.addObserver(self, selector: #selector(layerFailed), name: .AVSampleBufferDisplayLayerFailedToDecode, object: sampleLayer)
        NSWorkspace.shared.notificationCenter.addObserver(self, selector: #selector(didWake), name: NSWorkspace.didWakeNotification, object: nil)
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func makeBackingLayer() -> CALayer {
        let l = CALayer()
        l.backgroundColor = NSColor.black.cgColor
        return l
    }

    /// The video on its pixels in the view as it is now, and the pointer drawn to match.
    private func placeVideo() {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        sampleLayer.frame = videoRect
        scrim.frame = bounds
        CATransaction.commit()
        updateCursorImage()
    }

    // MARK: Video

    /// The format description for `pb`, kept while it fits (call with `formatLock` held). Its size
    /// and kind aren't enough: a sample with a description that differs in any tag isn't made at all.
    private func formatDescription(for pb: CVPixelBuffer) -> CMVideoFormatDescription? {
        if let fd = cachedFormat, CMVideoFormatDescriptionMatchesImageBuffer(fd, imageBuffer: pb) { return fd }
        var fd: CMVideoFormatDescription?
        guard CMVideoFormatDescriptionCreateForImageBuffer(allocator: nil, imageBuffer: pb, formatDescriptionOut: &fd) == noErr else { return nil }
        cachedFormat = fd
        return fd
    }

    /// Resets per-stream format cache / first-frame state before a new connection starts.
    func beginStream() {
        formatLock.lock()
        cachedFormat = nil
        streamHasFrame = false
        formatLock.unlock()
    }

    /// Displays a decoded frame at once (no B-frames, no timing: every frame is shown on arrival).
    /// Called on the VideoToolbox output thread: `AVSampleBufferDisplayLayer` enqueue/flush are
    /// thread-safe, so frames skip the main-queue hop. Returns whether the layer took it.
    @discardableResult
    func show(_ pb: CVPixelBuffer) -> Bool {
        // One lock across "this stream has a frame" and the enqueue, so `clearIfUnframed` can't
        // flush a frame that was just shown.
        formatLock.lock()
        defer { formatLock.unlock() }
        lastFrame = pb
        restorePolicy.frameShown()
        let taken = enqueue(pb)
        if dimmed && !holdDim {
            // A new stream's frame replaces the kept one: lift the scrim (the session normally
            // has already, when the stream started).
            DispatchQueue.main.async { [weak self] in self?.setDimmed(false) }
        }
        return taken
    }

    /// `isNew`: a frame of this stream (not the kept frame of an earlier one shown again).
    @discardableResult
    private func enqueue(_ pb: CVPixelBuffer, isNew: Bool = true) -> Bool {
        if sampleLayer.status == .failed { sampleLayer.flush() }
        guard sampleLayer.isReadyForMoreMediaData, let fd = formatDescription(for: pb) else { return false }
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: CMClockGetTime(CMClockGetHostTimeClock()), decodeTimeStamp: .invalid)
        var sb: CMSampleBuffer?
        guard CMSampleBufferCreateReadyWithImageBuffer(allocator: nil, imageBuffer: pb, formatDescription: fd, sampleTiming: &timing, sampleBufferOut: &sb) == noErr,
              let sb else { return false }
        if let arr = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: true), CFArrayGetCount(arr) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(arr, 0), to: CFMutableDictionary.self)
            let key: CFString = kCMSampleAttachmentKey_DisplayImmediately
            let yes: CFBoolean = kCFBooleanTrue
            CFDictionarySetValue(dict, Unmanaged.passUnretained(key).toOpaque(), Unmanaged.passUnretained(yes).toOpaque())
        }
        sampleLayer.enqueue(sb)
        if isNew { streamHasFrame = true }
        return true
    }

    @objc private func layerFailed() {
        let retry = formatLock.withLock { restorePolicy.layerFailed() }
        viewerLog("video layer failed: \(String(describing: sampleLayer.error))\(retry ? "" : " (not re-showing the last frame again)")")
        guard retry else { return }
        DispatchQueue.main.async { [weak self] in self?.restoreFrame() }
    }

    /// After sleep the layer may fail anew: give it a fresh restore budget, then re-show the frame.
    @objc private func didWake() {
        formatLock.withLock { restorePolicy.frameShown() }
        restoreFrame()
    }

    @objc func restoreFrame() {
        formatLock.withLock {
            guard let frame = lastFrame else { return }
            sampleLayer.flush()
            // Re-showing a kept frame (after sleep, say) doesn't make it the new stream's frame 1.
            enqueue(frame, isNew: false)
        }
    }

    /// The stream ended. `keepLastFrame`: leave its last frame on screen, dimmed, while the session
    /// reconnects (rather than going flat black); else clear the picture. Returns true if a frame
    /// was kept. Main thread.
    @discardableResult
    func endStream(keepLastFrame: Bool) -> Bool {
        resetPointer()
        let kept = formatLock.withLock { () -> Bool in
            streamHasFrame = false
            guard keepLastFrame, lastFrame != nil else {
                lastFrame = nil
                sampleLayer.flushAndRemoveImage()
                return false
            }
            return true
        }
        setDimmed(kept)
        return kept
    }

    /// Dims (or un-dims) the picture behind the status card. `hold`: stay dimmed when a frame
    /// arrives (one sent before the host's screen changed). Main thread.
    func setDimmed(_ on: Bool, hold: Bool = false) {
        let changed = formatLock.withLock { () -> Bool in
            defer { dimmed = on; holdDim = on && hold }
            return dimmed != on
        }
        guard changed else { return }
        CATransaction.begin()
        CATransaction.setAnimationDuration(on ? 0.25 : 0.15)
        scrim.opacity = on ? 1 : 0
        CATransaction.commit()
    }

    /// Drops a stale picture on `ServerHello` only if the new stream hasn't already displayed
    /// frame 1 (this also drops a frame kept from the previous stream). Main thread.
    func clearIfUnframed() {
        formatLock.withLock {
            if !streamHasFrame {
                lastFrame = nil
                sampleLayer.flushAndRemoveImage()
            }
        }
        setDimmed(false)
    }

    /// The rectangle the video occupies (view points).
    var videoRect: CGRect { PointerMath.videoRect(content: videoSize, in: bounds, scale: window?.backingScaleFactor ?? 2).rect }

    // MARK: Mouse

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for t in trackingAreas { removeTrackingArea(t) }
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .activeInActiveApp, .inVisibleRect, .cursorUpdate, .mouseEnteredAndExited],
                                       owner: self, userInfo: nil))
    }

    /// Relative mouse: this Mac's pointer is hidden and stays where it is, and only motion is reported.
    var pointerLocked = false {
        didSet {
            guard pointerLocked != oldValue else { return }
            pointerState.stopScrolling()
            if pointerLocked {
                // Over the picture, so that motion and clicks keep coming here.
                if let w = window, let main = NSScreen.screens.first {
                    let c = w.convertPoint(toScreen: convert(NSPoint(x: videoRect.midX, y: videoRect.midY), to: nil))
                    CGWarpMouseCursorPosition(CGPoint(x: c.x, y: main.frame.maxY - c.y))
                }
                CGAssociateMouseAndMouseCursorPosition(0)
                NSCursor.hide()
            } else {
                CGAssociateMouseAndMouseCursorPosition(1)
                NSCursor.unhide()
                applyCursorUnderPointer()
            }
            // Every report of the mouse on its own: merged ones lose the unaccelerated motion.
            NSEvent.isMouseCoalescingEnabled = !pointerLocked
        }
    }

    // MARK: Pen (§3.10)

    /// The pen that is near has its other end down.
    private var penIsEraser = false
    private var proximity: Any?

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if window == nil {
            if let proximity { NSEvent.removeMonitor(proximity) }
            proximity = nil
        } else if proximity == nil {
            proximity = NSEvent.addLocalMonitorForEvents(matching: .tabletProximity) { [weak self] e in
                guard let self else { return e }
                self.penIsEraser = e.isEnteringProximity && e.pointingDeviceType == .eraser
                // Every point of a line that is drawn, not only the last ones.
                NSEvent.isMouseCoalescingEnabled = !e.isEnteringProximity && !self.pointerLocked
                if !e.isEnteringProximity { self.input?.penLeft() }
                return e
            }
        }
    }

    static func penState(_ e: NSEvent, touches: Bool, eraser: Bool, x: Float, y: Float) -> PenState {
        var s = PenState(flags: touches ? [.inRange, .touches] : .inRange, x: x, y: y)
        if e.buttonMask.contains(.penLowerSide) { s.flags.insert(.barrel) }
        if e.buttonMask.contains(.penUpperSide) { s.flags.insert(.barrel2) }
        if eraser { s.flags.insert(.eraser) }
        if touches {
            // `pressure` has only 256 steps; the pen's own number has all of them.
            let fine = Float(e.cgEvent?.getDoubleValueField(.tabletEventPointPressure) ?? 0)
            s.pressure = max(PadState.part(fine > 0 ? fine : e.pressure), 1)
        }
        // Up is positive here.
        s.tiltX = PenState.degrees(e.tilt.x)
        s.tiltY = PenState.degrees(-e.tilt.y)
        // 0 is also what a pen without it says.
        if e.rotation != 0 { s.rotation = UInt16((e.rotation.truncatingRemainder(dividingBy: 360) + 360).truncatingRemainder(dividingBy: 360)) }
        return s
    }

    /// The driver of a tablet sends mouse events that also say what the pen does. False: this one is a mouse's.
    private func pen(_ e: NSEvent, touches: Bool) -> Bool {
        guard active, !pointerLocked, videoSize.width > 0, e.subtype == .tabletPoint else { return false }
        let p = convert(e.locationInWindow, from: nil), dragging = NSEvent.pressedMouseButtons != 0
        // Lifted beside the window it still ends here.
        guard dragging || touches || e.type == .leftMouseUp || isUnderPointer else {
            input?.penLeft()
            return false
        }
        let onControls = input?.pointerSeen(at: p, dragging: dragging) ?? false
        let n = PointerMath.normalize(p, in: videoRect, scale: window?.backingScaleFactor ?? 2)
        let s = Self.penState(e, touches: touches, eraser: penIsEraser, x: n.x, y: n.y)
        defer { if !touches, !bounds.contains(p) { input?.penLeft() } }
        return input?.pen(s, onControls: onControls && !dragging) ?? false
    }

    /// This window shows the other computer's pointer and moves it.
    private var takesPointer: Bool { window?.isKeyWindow == true || input?.sharesPointer == true }

    /// A key window hears of the pointer wherever it is; with several, it belongs to the one under it.
    private var isUnderPointer: Bool {
        guard input?.sharesPointer == true, let window else { return true }
        return NSWindow.windowNumber(at: NSEvent.mouseLocation, belowWindowWithWindowNumber: 0) == window.windowNumber
    }

    /// `releasing`: a button goes up, which ends a drag where the pointer is.
    private func pointer(_ e: NSEvent, releasing: Bool = false) {
        if pointerLocked {
            guard active else { return }
            // Without this Mac's acceleration: the PC applies its own. Events without that
            // (some trackpads and tools) have the accelerated motion.
            let x = e.cgEvent?.getDoubleValueField(.eventUnacceleratedPointerMovementX) ?? 0
            let y = e.cgEvent?.getDoubleValueField(.eventUnacceleratedPointerMovementY) ?? 0
            if x != 0 || y != 0 { input?.pointerMovedBy(dx: x, dy: y) } else { input?.pointerMovedBy(dx: Double(e.deltaX), dy: Double(e.deltaY)) }
            return
        }
        let p = convert(e.locationInWindow, from: nil)
        // A drag that began on the picture goes on over the controls.
        let dragging = !pointerState.buttons.isEmpty
        guard dragging || releasing || takesPointer && isUnderPointer else { return }
        let onControls = input?.pointerSeen(at: p, dragging: dragging) ?? false
        guard active, videoSize.width > 0, dragging || !onControls else { return }
        if dragging || releasing, input?.pointerDragged(to: p) == true { return }
        let n = PointerMath.normalize(p, in: videoRect, scale: window?.backingScaleFactor ?? 2)
        input?.pointerMoved(x: n.x, y: n.y)
    }

    private var pointerState = ViewerPointer()

    /// When the picture goes away, tell the session if a button still needs releasing.
    @discardableResult
    func resetPointer() -> Bool {
        defer { pointerState = ViewerPointer() }
        return !pointerState.buttons.isEmpty
    }

    private func button(_ e: NSEvent, _ b: UInt8, _ down: Bool) {
        guard active else { return }
        if down, input?.clickToCapture() == true { return }
        if b == 0, pen(e, touches: down) { return }
        guard pointerState.button(b, down: down) else { return }
        // The driver made a click of a barrel button. While the pen counts as near, it would pull the pointer back.
        if b != 0, e.subtype == .tabletPoint { input?.penLeft() }
        // With a locked pointer, only movement events carry relative motion.
        if !pointerLocked { pointer(e, releasing: !down) }
        input?.mouseButton(b, down: down)
    }

    // MARK: Files dropped here

    private static func files(_ s: NSDraggingInfo) -> [URL] {
        (s.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
    }

    /// Files that aren't on the disk: a mail, its attachments, pictures in Photos or on a web page.
    private static func promises(_ s: NSDraggingInfo) -> [NSFilePromiseReceiver] {
        (s.draggingPasteboard.readObjects(forClasses: [NSFilePromiseReceiver.self]) as? [NSFilePromiseReceiver]) ?? []
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        let there = Self.files(sender).count
        let n = there > 0 ? there : Self.promises(sender).count
        dropAllowed = n > 0 && sender.draggingSourceOperationMask.contains(.copy) && input?.filesDragged(count: n) == true
        return dropAllowed ? .copy : []
    }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { dropAllowed ? .copy : [] }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard dropAllowed else { return false }
        let urls = Self.files(sender)
        if !urls.isEmpty {
            input?.filesDropped(urls)
            return true
        }
        let promises = Self.promises(sender)
        input?.promisesDropped(promises)
        return !promises.isEmpty
    }

    override func mouseMoved(with e: NSEvent) { if !pen(e, touches: false) { pointer(e) } }
    override func mouseExited(with e: NSEvent) {
        pointerState.stopScrolling()
        let dragging = NSEvent.pressedMouseButtons != 0
        _ = input?.pointerSeen(at: nil, dragging: dragging)
        if !dragging { input?.penLeft() }
    }
    override func mouseDragged(with e: NSEvent) { if !pen(e, touches: true), pointerState.buttons.contains(0) { pointer(e) } }
    override func rightMouseDragged(with e: NSEvent) { if pointerState.buttons.contains(1) { pointer(e) } }
    override func otherMouseDragged(with e: NSEvent) { if let b = otherButton(e), pointerState.buttons.contains(b) { pointer(e) } }
    override func mouseDown(with e: NSEvent) { if active { button(e, 0, true) } else { super.mouseDown(with: e) } }
    override func mouseUp(with e: NSEvent) { if active { button(e, 0, false) } else { super.mouseUp(with: e) } }
    override func rightMouseDown(with e: NSEvent) { if active { button(e, 1, true) } else { super.rightMouseDown(with: e) } }
    override func rightMouseUp(with e: NSEvent) { if active { button(e, 1, false) } else { super.rightMouseUp(with: e) } }
    override func otherMouseDown(with e: NSEvent) { if let b = otherButton(e) { button(e, b, true) } }
    override func otherMouseUp(with e: NSEvent) { if let b = otherButton(e) { button(e, b, false) } }

    /// NSEvent button 2 = middle, 3 = back, 4 = forward (PROTOCOL.md buttons 2/3/4).
    private func otherButton(_ e: NSEvent) -> UInt8? {
        guard active, (2...4).contains(e.buttonNumber) else { return nil }
        return UInt8(e.buttonNumber)
    }

    override func scrollWheel(with e: NSEvent) {
        guard active else { pointerState.stopScrolling(); super.scrollWheel(with: e); return }
        let p = convert(e.locationInWindow, from: nil)
        guard takesPointer, videoSize.width > 0,
              pointerLocked || (isUnderPointer && bounds.contains(p) && input?.isOverControls(p) != true) else {
            pointerState.stopScrolling()
            return
        }
        if e.phase.contains(.cancelled) || e.momentumPhase.contains(.cancelled) {
            pointerState.stopScrolling()
            return
        }
        let event: ViewerPointer.ScrollEvent
        if e.momentumPhase.isEmpty && e.phase.isEmpty { event = .wheel }
        else if e.momentumPhase.isEmpty && e.phase.contains(.began) { event = .began }
        else { event = .continued }
        let action = pointerState.scroll(event)
        defer { if e.momentumPhase.contains(.ended) { pointerState.stopScrolling() } }
        guard action != .ignore else { return }
        // The pointer may already have been here when the picture appeared. Never use a
        // scroll event's deltas as relative mouse motion or pull a drag back to this display.
        if action == .position, !pointerLocked, pointerState.buttons.isEmpty {
            let n = PointerMath.normalize(p, in: videoRect, scale: window?.backingScaleFactor ?? 2)
            input?.pointerMoved(x: n.x, y: n.y)
        }
        let dx = Double(e.scrollingDeltaX), dy = Double(e.scrollingDeltaY)
        if dx != 0 || dy != 0 { input?.scrolled(dx: dx, dy: dy, precise: e.hasPreciseScrollingDeltas) }
    }

    // Keys are taken by KeyCapture before they get here; don't beep for the ones it lets through
    // while streaming (none, normally).
    override func keyDown(with e: NSEvent) { if !active { super.keyDown(with: e) } }
    override func keyUp(with e: NSEvent) { if !active { super.keyUp(with: e) } }

    // MARK: Cursor

    func setHostCursor(_ shape: ViewerCursorCache.Shape?, visible: Bool) {
        guard visible != hostCursorVisible || shape != hostShape else { return }
        hostShape = shape
        guard visible || hostCursorVisible else { return }
        hostCursorVisible = visible
        updateCursorImage()
    }

    func setHostCursorVisible(_ visible: Bool) {
        guard visible != hostCursorVisible else { return }
        hostCursorVisible = visible
        updateCursorImage()
    }

    func resetHostCursor() {
        hostShape = nil
        hostCursorVisible = true
        updateCursorImage()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        placeVideo()
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        placeVideo()
    }

    /// Points per host pixel: the video is drawn at `videoRect` (points) for `videoSize` pixels.
    private var pointsPerHostPixel: CGFloat {
        guard videoSize.width > 0 else { return 1 / (window?.backingScaleFactor ?? 2) }
        return videoRect.width / videoSize.width
    }

    private func updateCursorImage() {
        var c = NSCursor.arrow
        if active {
            if !hostCursorVisible {
                c = VideoView.blankCursor
            } else if let s = hostShape, let made = VideoView.makeCursor(s, pointsPerPixel: pointsPerHostPixel) {
                c = made
            }
        }
        cursor = c
        window?.invalidateCursorRects(for: self)
        applyCursorUnderPointer()
    }

    /// A sheet can close while the pointer is stationary. AppKit may not send
    /// another cursorUpdate when the session becomes key again.
    func applyCursorUnderPointer() {
        guard let w = window, w.attachedSheet == nil, takesPointer, !pointerLocked, isUnderPointer else { return }
        let p = convert(w.mouseLocationOutsideOfEventStream, from: nil)
        guard bounds.contains(p) else { return }
        if input?.isOverControls(p) == true { NSCursor.arrow.set() } else { cursor.set() }
    }

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: cursor)
    }

    override func cursorUpdate(with event: NSEvent) {
        guard takesPointer else { return super.cursorUpdate(with: event) }
        if input?.isOverControls(convert(event.locationInWindow, from: nil)) == true { NSCursor.arrow.set() } else { cursor.set() }
    }

    /// Cached pixels (BGRA, premultiplied alpha, top-down rows) -> NSCursor.
    static func makeCursor(_ s: ViewerCursorCache.Shape, pointsPerPixel k: CGFloat) -> NSCursor? {
        guard s.w > 0, s.h > 0, s.w <= 256, s.h <= 256, s.bgra.count >= s.w * s.h * 4, k > 0 else { return nil }
        guard let provider = CGDataProvider(data: s.bgra as CFData), let space = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
        let info = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        guard let cg = CGImage(width: s.w, height: s.h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: s.w * 4, space: space, bitmapInfo: info,
                               provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent) else { return nil }
        let img = NSImage(cgImage: cg, size: NSSize(width: CGFloat(s.w) * k, height: CGFloat(s.h) * k))
        let hot = NSPoint(x: min(CGFloat(s.hotX), CGFloat(s.w - 1)) * k, y: min(CGFloat(s.hotY), CGFloat(s.h - 1)) * k)
        return NSCursor(image: img, hotSpot: hot)
    }
}
