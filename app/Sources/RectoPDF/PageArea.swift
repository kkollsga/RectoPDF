import AppKit
import IOSurface
import QuartzCore

/// The view that holds page layers. It's flipped, so y runs down the document as it does in Rust's numbers. It draws nothing itself. What the pointer does here goes straight to `PageArea`, where QA goes too.
final class PageDocumentView: NSView {
    weak var pointer: PageArea?

    override var isFlipped: Bool { true }
    override var isOpaque: Bool { false }
    override var wantsUpdateLayer: Bool { true }
    override func updateLayer() {}
    override class var isCompatibleWithResponsiveScrolling: Bool { true }

    /// The I-beam goes by where the pointer is, so it's told of moves in the visible part. Nothing runs with no pointer moving.
    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for area in trackingAreas where area.owner === self { removeTrackingArea(area) }
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .cursorUpdate, .mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil))
    }

    override func mouseDown(with event: NSEvent) {
        // Control-click is a right click on a Mac, and this doesn't pass it up to anything that would know. `menu(for:)` makes this pane the one read first.
        if event.modifierFlags.contains(.control) {
            if let menu = menu(for: event) { NSMenu.popUpContextMenu(menu, with: event, for: self) }
            return
        }
        pointer?.pointerDown(atWindow: event.locationInWindow, clicks: event.clickCount, shift: event.modifierFlags.contains(.shift))
    }

    override func mouseDragged(with event: NSEvent) {
        pointer?.pointerDragged(atWindow: event.locationInWindow)
    }

    override func mouseUp(with event: NSEvent) {
        pointer?.pointerUp()
    }

    override func mouseMoved(with event: NSEvent) {
        pointer?.pointerMoved(atWindow: event.locationInWindow)
    }

    override func cursorUpdate(with event: NSEvent) {
        pointer?.pointerMoved(atWindow: event.locationInWindow)
    }

    override func mouseExited(with event: NSEvent) {
        pointer?.pointerLeft()
    }

    /// A swipe on the trackpad, as the system sends it with its setting for swiping between pages: Rust says which way that goes.
    override func swipe(with event: NSEvent) {
        pointer?.swiped(deltaX: event.deltaX)
    }

    /// What a right-click offers, from Rust's list. Each goes by a standard selector, up the chain to whoever has it, and the system adds Services by itself once something answers for them.
    override func menu(for event: NSEvent) -> NSMenu? {
        // In a comparison, a right-click on a pane is about that pane: it's the one read from here, and the menu ticks its own layout and acts on it.
        pointer?.focus()
        return pointer?.contextMenu()
    }
}

/// The page area's scrolling. ⌘ with a wheel or two fingers zooms instead, and doesn't also scroll.
final class PageScrollView: NSScrollView {
    var commandScrolled: ((NSEvent) -> Void)?
    /// A pinch's step, which AppKit makes as a change of magnification and then of the view's origin, run so the page view hears of it once (`PageArea.zooming`).
    var magnifying: ((() -> Void) -> Void)?
    /// Plain wheels handed on to AppKit's own scrolling, for QA.
    private(set) var wheelsPassedOn = 0

    override func magnify(with event: NSEvent) {
        guard let magnifying else { return super.magnify(with: event) }
        magnifying { super.magnify(with: event) }
    }

    override func scrollWheel(with event: NSEvent) {
        if event.modifierFlags.contains(.command) {
            commandScrolled?(event)
        } else {
            wheelsPassedOn += 1
            super.scrollWheel(with: event)
        }
    }
}

/// Keeps a document shorter than the window in the middle, and lets a taller one scroll past its top and its end by the room Rust gives, the rest of the margin at each end. Across, where a page sits and how far the view can go is Rust's: it centres each row in the view at the zoom the view has and makes the document as wide as the view or the widest row showing (`layout/across.rs`), so the document is never narrower than the view once Rust has answered, and the thumb across shows exactly when it's wider.
final class CenteringClipView: NSClipView {
    override var isFlipped: Bool { true }
    /// How far past the document's top and its end the view may go, in the document's points.
    var room: (top: CGFloat, bottom: CGFloat) = (0, 0)

    // A page shorter than the window leaves room around it that's this view's. A click there is a click off the text.
    override func mouseDown(with event: NSEvent) {
        documentView?.mouseDown(with: event)
    }

    override func mouseDragged(with event: NSEvent) {
        documentView?.mouseDragged(with: event)
    }

    override func mouseUp(with event: NSEvent) {
        documentView?.mouseUp(with: event)
    }

    override func constrainBoundsRect(_ proposedBounds: NSRect) -> NSRect {
        var rect = super.constrainBoundsRect(proposedBounds)
        if let document = documentView {
            // Only between a zoom out and Rust's answer to it, a moment in the same turn: the document laid out for the old zoom, centred as Rust will centre it.
            if rect.width > document.frame.width { rect.origin.x = (document.frame.width - rect.width) / 2 }
            if rect.height > document.frame.height {
                rect.origin.y = (document.frame.height - rect.height) / 2
            } else if room != (0, 0) {
                rect.origin.y = min(max(proposedBounds.origin.y, -room.top), document.frame.height - rect.height + room.bottom)
            }
        }
        return rect
    }
}

/// Page layers holding IOSurface tiles. All it does is apply what Rust says, in one transaction, and tell Rust where the view is. The surfaces are shown as they are, so there's no copy between the renderer and the compositor.
@MainActor final class PageArea: NSObject {
    let scrollView = PageScrollView()
    let documentView = PageDocumentView()
    /// The slim thumb over the right edge, in place of the system's scroller and its track (owner, 2026-11-08: "Scroll bar track is quite wide. Can you make it thinner with a small margin on the right side so its centered on the thumb?"), the same as the sidebar's.
    let thumb = ThumbView()
    /// Its counterpart along the bottom for a page wider than the pane.
    let across = HorizontalThumbView()
    private let core: AppCore
    private let isQuiet: Bool
    /// Which pane this is, left to right: 0 with one tab showing. Rust's page view for it goes by this.
    let pane: UInt32
    private var pageLayers: [UInt32: CALayer] = [:]
    private var tiles: [UInt64: (layer: CALayer, page: UInt32)] = [:]
    private var tilesOnPage: [UInt32: [UInt64]] = [:]
    /// Live GPU tile shift deltas per page so tiles arriving mid-shift inherit the active translation (Astra S4).
    private var activeTileShifts: [UInt32: CGPoint] = [:]
    /// Detached stale tile layers retained briefly at `-0.5` zPosition during an active <= 1.5 s crop hold
    /// so replacement renders never flash blank between detach and attach (Astra Round 3 S1 + S3: `isReplacement`
    /// keeps detached replacement tiles at `CATransform3DIdentity` so they are never shifted twice).
    private var heldStaleTileLayers: [UInt32: [(layer: CALayer, isReplacement: Bool)]] = [:]
    /// Tile IDs attached as new replacement tiles during a crop hold (their crop/shift is already baked in, so
    /// `applyLiveTileShift` must keep them at `CATransform3DIdentity` — Astra Round 2 S3).
    private var replacementTileIds: [UInt32: Set<UInt64>] = [:]
    private var spareLayers: [CALayer] = []
    private var live = false
    private var scrolledTo: UInt64 = 0
    private var applying = false
    private var viewportDirty = false
    private var closed = false
    private var fit: Double = 1
    /// Warm paper: a colour multiplied over each page by the compositor.
    private var tint: UInt32?
    private var tintLayers: [UInt32: CALayer] = [:]
    /// What's selected, one layer on a page that has any: a page's sublayer, so it scrolls and zooms with the page, and it's no tile's business. Under the tint, so warm paper warms it too.
    private var highlightLayers: [UInt32: CAShapeLayer] = [:]
    private var highlightRects: [UInt32: [HighlightRect]] = [:]
    /// The tab's unsaved highlights, as Rust last gave them.
    private let marks = PageMarks()
    /// The snapshot tool's box, on the one page it's being drawn on: a page's sublayer, as a highlight is, so it scrolls and zooms with it.
    private var snapshotBox: (page: UInt32, layer: CAShapeLayer)?
    /// An image picked with a click, its box where Rust says: a page's sublayer, as the snapshot tool's box is.
    private var imageBox: (page: UInt32, layer: CAShapeLayer)?
    /// In-place text editor overlay & `NSTextInputClient` host (Edit Mode M4).
    private let textOverlay: TextEditorOverlayController
    private var highlightDark = false
    private var highlightLighten = false
    private var windowIsActive = true
    /// The pointer's look, as Rust said: `link`, `ibeam` or `arrow`.
    private(set) var cursorLook = "arrow"
    var cursorIsIBeam: Bool { cursorLook == "ibeam" }
    /// Where the link under the pointer goes, in Rust's words, for the window to show. Told only when it changes.
    var linkHintChanged: ((String?) -> Void)?
    private(set) var linkHint: String?
    /// A drag that's gone past the view's edge, and where it is, for the timer that keeps it scrolling.
    private var dragInWindow: NSPoint?
    private var autoscrollTimer: Timer?
    private(set) var worstPointerMicros: UInt64 = 0
    private(set) var pointerSteps: UInt64 = 0

    private let delegateAutoscrollEvery: TimeInterval
    /// Told when the zoom or the page's fit has changed, for the zoom level in the top left. Asked on each viewport, and only called on a change.
    var zoomChanged: (() -> Void)?
    private var toldZoom: (Double, Double) = (0, 0)

    init(core: AppCore, limits: ReaderLimits, isQuiet: Bool, pane: UInt32 = 0) {
        self.core = core
        self.isQuiet = isQuiet
        self.pane = pane
        self.textOverlay = TextEditorOverlayController(core: core)
        delegateAutoscrollEvery = limits.autoscrollEverySeconds
        super.init()
        textOverlay.inputView.onSync = { [weak self] in self?.syncTextEditorOverlay() }
        textOverlay.onLiveTileShift = { [weak self] page, delta in
            self?.applyLiveTileShift(page: page, delta: delta)
        }
        textOverlay.onReleaseCropHold = { [weak self] page in
            self?.releaseHeldStaleTiles(page: page)
        }
        let clip = CenteringClipView()
        scrollView.contentView = clip
        scrollView.documentView = documentView
        documentView.pointer = self
        // The page goes under the transparent title bar, with nothing above or over it.
        scrollView.automaticallyAdjustsContentInsets = false
        scrollView.commandScrolled = { [weak self] event in self?.commandScroll(event) }
        scrollView.magnifying = { [weak self] change in
            guard let self else { return change() }
            self.zooming(change)
        }
        // Up and down, the slim thumb and no track, whatever the system's setting (owner, 2026-11-07: "the scroll thumb always visible, the rail always hidden"). Across, when zoomed past the window, the slim thumb along the bottom (`HorizontalThumbView`): no system scroller anywhere on a page area, as a fading one's knob animation kept every pane's scroller for good.
        scrollView.hasVerticalScroller = false
        scrollView.hasHorizontalScroller = false
        scrollView.allowsMagnification = true
        scrollView.minMagnification = limits.minZoom
        scrollView.maxMagnification = limits.maxZoom
        scrollView.usesPredominantAxisScrolling = true
        scrollView.wantsLayer = true
        documentView.wantsLayer = true
        documentView.layerContentsRedrawPolicy = .never
        clip.postsBoundsChangedNotifications = true
        ThumbView.configure(core)
        thumb.list = "pages"
        thumb.room = { [weak clip] in clip?.room ?? (0, 0) }
        thumb.scrollTo = { [weak self] y in self?.thumbMoved(to: y) }
        thumb.attach(to: scrollView)
        across.scrollTo = { [weak self] x in self?.scroll(acrossTo: x) }
        across.attach(to: scrollView)
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(viewMoved), name: NSView.boundsDidChangeNotification, object: clip)
        center.addObserver(self, selector: #selector(pinchStarted), name: NSScrollView.willStartLiveMagnifyNotification, object: scrollView)
        center.addObserver(self, selector: #selector(pinchEnded), name: NSScrollView.didEndLiveMagnifyNotification, object: scrollView)
        center.addObserver(self, selector: #selector(systemColoursChanged), name: NSColor.systemColorsDidChangeNotification, object: nil)
    }

    /// The clip view moved. It's the reader's only while something of theirs is moving it: a wheel or two fingers, with their momentum, the scroller dragged, a key, a drag past the edge, or `scroll(by:)`. A layout, a resize or a document smaller than the view being centred moves it too, and that isn't the reader leading the other panes: found by restoring a comparison with a map in a pane, which took the reading pane and moved the others.
    @objc private func viewMoved() {
        sendViewport(byReader: !applying && (readerScrolling || PageArea.isReadersOwn(NSApp.currentEvent)))
        // The page moved under a still pointer, by a jump or a scroll, and the system sends no move for that: a link's hand and hint showing are asked again, so they don't stay over what's no longer a link.
        if let place = lastPointer, linkHint != nil || cursorLook == "link" {
            pointerMoved(atWindow: place)
        }
    }

    /// Where the pointer last moved over the page, in the window, until it leaves.
    private var lastPointer: NSPoint?

    /// Set while `scroll(by:)` moves the view, which is what a scroll does, and what QA and the drag past the edge call.
    private var readerScrolling = false

    /// Whether the event being handled now is the reader's hand on the view.
    private static func isReadersOwn(_ event: NSEvent?) -> Bool {
        guard let event else { return false }
        return [.scrollWheel, .leftMouseDragged, .leftMouseDown, .keyDown, .swipe].contains(event.type)
    }

    @objc private func pinchStarted() {
        setLive(true)
    }

    @objc private func pinchEnded() {
        setLive(false)
    }

    func setLive(_ live: Bool) {
        self.live = live
        sendViewport()
    }

    /// The tint Rust says goes over each page, if any. One layer a page on screen, and no tile or render changes: white becomes the colour, and black stays black.
    func setTint(_ rgb: UInt32?) {
        guard rgb != tint else { return }
        tint = rgb
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for (page, layer) in pageLayers { applyTint(to: layer, page: page) }
        CATransaction.commit()
    }

    private func applyTint(to page: CALayer, page number: UInt32) {
        guard let tint else {
            tintLayers.removeValue(forKey: number)?.removeFromSuperlayer()
            return
        }
        let layer = tintLayers[number] ?? {
            let made = CALayer()
            made.compositingFilter = "multiplyBlendMode"
            made.anchorPoint = .zero
            made.zPosition = 10
            page.addSublayer(made)
            tintLayers[number] = made
            return made
        }()
        layer.frame = page.bounds
        layer.backgroundColor = Theme.rgb(tint).cgColor
    }

    /// For a shot. `render(in:)` leaves compositing filters out, so the tint is left off and the same multiply is done to the picture after: same colour, same sum, in a different place.
    func tintRectsForShot(in view: NSView) -> (rgb: UInt32, rects: [NSRect])? {
        guard let tint else { return nil }
        // Only where the pages can show: a zoomed page's rectangle runs under the sidebar, which the compositor's own tint can't reach.
        let visible = scrollView.convert(scrollView.bounds, to: view)
        let rects = pageLayers.values.compactMap { page -> NSRect? in
            // The frame is where the page shows, turned or not.
            let clipped = documentView.convert(page.frame, to: view).intersection(visible)
            return clipped.isNull ? nil : clipped
        }
        return (tint, rects)
    }

    /// Whether any page showing is under a rectangle of a view, for QA: what sits in the top right corner must never be over the page.
    func pagesOverlap(_ rect: NSRect, in view: NSView) -> Bool {
        let visible = scrollView.convert(scrollView.bounds, to: view)
        return pageLayers.values.contains { page in
            let shown = documentView.convert(page.frame, to: view).intersection(visible)
            return !shown.isNull && shown.intersects(rect)
        }
    }

    /// Whether every page showing stays inside this pane, for QA: a page of one pane mustn't run under the next.
    func pagesInside() -> Bool {
        let visible = scrollView.bounds
        return pageLayers.values.allSatisfy { page in
            let shown = documentView.convert(page.frame, to: scrollView).intersection(visible)
            return shown.isNull || (shown.minX >= visible.minX - 0.5 && shown.maxX <= visible.maxX + 0.5)
        }
    }

    /// The room left and right of each page showing, in the page area's own points, for QA: the property that the pages are centred is that the two are equal.
    func pageGutters() -> [[String: Any]] {
        let visible = scrollView.bounds
        return pageLayers.sorted { $0.key < $1.key }.compactMap { page, layer in
            let shown = documentView.convert(layer.frame, to: scrollView)
            guard shown.intersects(visible) else { return nil }
            return ["page": page, "left": shown.minX - visible.minX, "right": visible.maxX - shown.maxX]
        }
    }

    func hideTintForShot(_ hidden: Bool) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for layer in tintLayers.values { layer.isHidden = hidden }
        CATransaction.commit()
        CATransaction.flush()
    }

    /// The system's selection colour, as Rust says which goes over this paper: the page's, and not the window's. With the window not key, the quieter one, as in any Mac app.
    func setHighlightLook(darkColour: Bool, lighten: Bool, active: Bool) {
        guard darkColour != highlightDark || lighten != highlightLighten || active != windowIsActive else { return }
        highlightDark = darkColour
        highlightLighten = lighten
        windowIsActive = active
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for layer in highlightLayers.values { styleHighlight(layer) }
        CATransaction.commit()
    }

    /// The Mac's accent colour changed.
    @objc private func systemColoursChanged() {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for layer in highlightLayers.values { styleHighlight(layer) }
        CATransaction.commit()
    }

    private func highlightColour() -> NSColor {
        let wanted = windowIsActive ? NSColor.selectedTextBackgroundColor : NSColor.unemphasizedSelectedTextBackgroundColor
        var colour = wanted
        (NSAppearance(named: highlightDark ? .darkAqua : .aqua) ?? NSAppearance.currentDrawing()).performAsCurrentDrawingAppearance {
            colour = wanted.usingColorSpace(.sRGB) ?? wanted
        }
        return colour
    }

    private func styleHighlight(_ layer: CAShapeLayer) {
        layer.fillColor = highlightColour().cgColor
        layer.compositingFilter = highlightLighten ? "lightenBlendMode" : "multiplyBlendMode"
    }

    private func applyHighlight(page: UInt32, rects: [HighlightRect]) {
        guard let parent = pageLayers[page], !rects.isEmpty else {
            highlightLayers.removeValue(forKey: page)?.removeFromSuperlayer()
            highlightRects.removeValue(forKey: page)
            return
        }
        let layer = highlightLayers[page] ?? {
            let made = CAShapeLayer()
            made.anchorPoint = .zero
            made.zPosition = 5
            styleHighlight(made)
            parent.addSublayer(made)
            highlightLayers[page] = made
            return made
        }()
        layer.frame = parent.bounds
        let path = CGMutablePath()
        for rect in rects { path.addRect(CGRect(x: rect.x, y: rect.y, width: rect.width, height: rect.height)) }
        layer.path = path
        highlightRects[page] = rects
    }

    /// For a shot: `render(in:)` leaves compositing filters out, so a highlight would hide the page. They come off, and the same sum is done on the picture, as for the tint.
    func highlightsForShot(in view: NSView) -> (rgb: UInt32, lighten: Bool, rects: [NSRect])? {
        guard !highlightRects.isEmpty, let colour = highlightColour().usingColorSpace(.sRGB) else { return nil }
        let channel = { (value: CGFloat) in UInt32((value * 255).rounded()) }
        let rgb = channel(colour.redComponent) << 16 | channel(colour.greenComponent) << 8 | channel(colour.blueComponent)
        let visible = scrollView.convert(scrollView.bounds, to: view)
        var rects: [NSRect] = []
        for (number, pieces) in highlightRects {
            guard let page = pageLayers[number] else { continue }
            for piece in pieces {
                let inDocument = page.convert(CGRect(x: piece.x, y: piece.y, width: piece.width, height: piece.height), to: documentView.layer)
                let clipped = documentView.convert(inDocument, to: view).intersection(visible)
                if !clipped.isNull { rects.append(clipped) }
            }
        }
        return (rgb, highlightLighten, rects)
    }

    /// The unsaved highlights, for a shot, as [`highlightsForShot`] does the selection's.
    func marksForShot(in view: NSView) -> (rgb: UInt32, lighten: Bool, rects: [NSRect])? {
        guard let drawn = marks.forShot else { return nil }
        let visible = scrollView.convert(scrollView.bounds, to: view)
        let rects = drawn.byPage.flatMap { number, pieces in
            pieces.compactMap { piece -> NSRect? in
                guard let page = pageLayers[number] else { return nil }
                let inDocument = page.convert(CGRect(x: piece.x, y: piece.y, width: piece.width, height: piece.height), to: documentView.layer)
                let clipped = documentView.convert(inDocument, to: view).intersection(visible)
                return clipped.isNull ? nil : clipped
            }
        }
        return (drawn.rgb, drawn.lighten, rects)
    }

    func hideMarksForShot(_ hidden: Bool) {
        marks.hideForShot(hidden)
    }

    func hideHighlightsForShot(_ hidden: Bool) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for layer in highlightLayers.values { layer.isHidden = hidden }
        CATransaction.commit()
        CATransaction.flush()
    }

    private func measured(_ work: () -> Void) {
        let started = CACurrentMediaTime()
        work()
        pointerSteps += 1
        worstPointerMicros = max(worstPointerMicros, UInt64((CACurrentMediaTime() - started) * 1_000_000))
    }

    /// What a press does, whoever made it: the mouse, or QA by the same window coordinates.
    func pointerDown(atWindow place: NSPoint, clicks: Int, shift: Bool) {
        takeKeyboardFromSidebar()
        measured {
            let point = documentView.convert(place, from: nil)
            if textOverlay.beginM5Drag(atDocument: point, pageLayers: pageLayers, documentView: documentView) {
                syncTextEditorOverlay(forceRedraw: true)
                return
            }
            if textOverlay.shouldInterceptPointer(atDocument: point, pageLayers: pageLayers, documentView: documentView) {
                textOverlay.handleClick(atDocument: point, clicks: clicks, shift: shift)
                syncTextEditorOverlay()
                return
            }
            dragInWindow = place
            apply(core.selectionPress(pane: pane, x: point.x, y: point.y, clicks: UInt32(max(clicks, 0)), shift: shift))
        }
    }

    func pointerDragged(atWindow place: NSPoint) {
        measured {
            let point = documentView.convert(place, from: nil)
            if textOverlay.updateM5Drag(atDocument: point, pageLayers: pageLayers, documentView: documentView) { return }
            if textOverlay.acceptsPointer && textOverlay.hasDraft { return }
            dragInWindow = place
            apply(core.selectionDrag(pane: pane, x: point.x, y: point.y))
            keepScrollingIfPastTheEdge()
        }
    }

    func pointerUp() {
        measured {
            if textOverlay.endM5Drag(pageLayers: pageLayers, docLayer: documentView.layer) {
                syncTextEditorOverlay(forceRedraw: true)
                return
            }
            if textOverlay.acceptsPointer && textOverlay.hasDraft && dragInWindow == nil { return }
            dragInWindow = nil
            autoscrollTimer?.invalidate()
            autoscrollTimer = nil
            apply(core.selectionRelease(pane: pane))
        }
    }

    func pointerMoved(atWindow place: NSPoint) {
        lastPointer = place
        measured {
            // Over the scroller or anything else above the page, it isn't the page's cursor to set.
            let inFrame = scrollView.superview?.convert(place, from: nil) ?? place
            let onPage = scrollView.hitTest(inFrame) === documentView || isQuiet
            let point = documentView.convert(place, from: nil)
            if textOverlay.acceptsPointer && pane == core.readingPane() && onPage {
                if textOverlay.isPlaceBoxMode {
                    setCursor("crosshair")
                    setLinkHint(nil)
                    return
                }
                if textOverlay.isCropActive {
                    setCursor(textOverlay.cropCursor(atDocument: point, pageLayers: pageLayers, documentView: documentView))
                    setLinkHint(nil)
                    return
                }
                textOverlay.handleHover(atDocument: point)
                syncTextEditorOverlay()
                setCursor(textOverlay.hoveredEditable ? "ibeam" : "arrow")
                setLinkHint(nil)
                return
            }
            let look = onPage ? core.pointerLook(pane: pane, x: point.x, y: point.y) : PointerLook(cursor: "arrow", hint: nil)
            setCursor(look.cursor)
            setLinkHint(look.hint)
        }
    }

    /// Called whenever the reading pane's text editor overlay updates its formatting model.
    var onTextFormatChanged: ((TextFormatModel?) -> Void)?
    /// Called whenever the reading pane's M5 overlay updates `pageGrid` or requests an open/save dialog.
    var onM5OverlayChanged: ((Bool, String?) -> Void)?

    /// Synchronizes Rust's in-place text editor overlay & `NSTextInputClient` onto this pane's page layers.
    func syncTextEditorOverlay(forceRedraw: Bool = false) {
        let isReading = pane == core.readingPane()
        textOverlay.sync(
            pageLayers: pageLayers,
            documentView: documentView,
            scrollView: scrollView,
            backing: backing,
            isQuiet: isQuiet,
            isReadingPane: isReading,
            forceRedraw: forceRedraw
        )
        if isReading {
            onTextFormatChanged?(textOverlay.model?.format)
            onM5OverlayChanged?(textOverlay.model?.pageGrid ?? false, textOverlay.model?.dialog)
        }
    }

    func pointerLeft() {
        lastPointer = nil
        setCursor("arrow")
        setLinkHint(nil)
    }

    /// A swipe, by what the system's swipe calls.
    func swiped(deltaX: Double) {
        _ = core.act(action: .swiped(deltaX: deltaX))
    }

    private func setCursor(_ look: String) {
        cursorLook = look
        // A quiet run's pointer is nobody's, and the real one's left alone.
        guard !isQuiet else { return }
        switch look {
        case "link": NSCursor.pointingHand.set()
        case "ibeam": NSCursor.iBeam.set()
        case "crosshair": NSCursor.crosshair.set()
        case "openhand": NSCursor.openHand.set()
        default: NSCursor.arrow.set()
        }
    }

    private func releaseHeldStaleTiles(page: UInt32) {
        replacementTileIds.removeValue(forKey: page)
        guard let stale = heldStaleTileLayers.removeValue(forKey: page) else { return }
        for entry in stale {
            entry.layer.zPosition = 0
            recycle(entry.layer)
        }
    }

    private func releaseAllHeldStaleTiles() {
        replacementTileIds.removeAll()
        for page in Array(heldStaleTileLayers.keys) {
            releaseHeldStaleTiles(page: page)
        }
    }

    /// Translates stale/live tile sublayers on `page` on the GPU during Crop shift drags while keeping any
    /// already-shifted replacement tiles at `CATransform3DIdentity` (Astra Round 2 S3).
    private func applyLiveTileShift(page: UInt32, delta: CGPoint?) {
        if let delta {
            activeTileShifts[page] = delta
        } else {
            activeTileShifts.removeValue(forKey: page)
            replacementTileIds.removeValue(forKey: page)
        }
        let ids = tilesOnPage[page] ?? []
        let stale = heldStaleTileLayers[page] ?? []
        let replacements = replacementTileIds[page] ?? []
        guard !ids.isEmpty || !stale.isEmpty else { return }
        let transform = delta.map { CATransform3DMakeTranslation($0.x, $0.y, 0) } ?? CATransform3DIdentity
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for id in ids {
            if delta != nil && replacements.contains(id) {
                tiles[id]?.layer.transform = CATransform3DIdentity
            } else {
                tiles[id]?.layer.transform = transform
            }
        }
        for entry in stale {
            if delta != nil && entry.isReplacement {
                entry.layer.transform = CATransform3DIdentity
            } else {
                entry.layer.transform = transform
            }
        }
        CATransaction.commit()
    }

    private func setLinkHint(_ hint: String?) {
        guard hint != linkHint else { return }
        linkHint = hint
        linkHintChanged?(hint)
    }

    /// The snapshot tool's box where Rust says, or none. A dashed line in the system's accent colour over a light wash of it, so it shows on any paper.
    private func applySnapshotBox(page: UInt32, rect: HighlightRect?) {
        if let shown = snapshotBox, shown.page != page || rect == nil {
            shown.layer.removeFromSuperlayer()
            snapshotBox = nil
        }
        guard let rect, let parent = pageLayers[page] else { return }
        let layer = snapshotBox?.layer ?? {
            let made = CAShapeLayer()
            made.anchorPoint = .zero
            made.zPosition = 20
            made.lineDashPattern = [4, 3]
            parent.addSublayer(made)
            snapshotBox = (page, made)
            return made
        }()
        let accent = NSColor.controlAccentColor.usingColorSpace(.sRGB) ?? .systemBlue
        layer.strokeColor = accent.cgColor
        layer.fillColor = accent.withAlphaComponent(0.12).cgColor
        // The line stays a point wide at any zoom.
        layer.lineWidth = 1 / max(parent.affineTransform().a.magnitude + parent.affineTransform().b.magnitude, 0.01) / max(scrollView.magnification, 0.01)
        layer.frame = parent.bounds
        layer.path = CGPath(rect: CGRect(x: rect.x, y: rect.y, width: rect.width, height: rect.height), transform: nil)
    }

    /// The image picked with a click, its box where Rust says, or none. A solid line in the system's accent colour, two points wide at any zoom, over a
    /// light wash of it: a selection, where the snapshot tool's box is dashed. A box that can't be drawn is left off, as a renderer's output is.
    private func applyImageBox(page: UInt32, rect: HighlightRect?) {
        if let shown = imageBox, shown.page != page || rect == nil {
            shown.layer.removeFromSuperlayer()
            imageBox = nil
        }
        guard let rect, [rect.x, rect.y, rect.width, rect.height].allSatisfy(\.isFinite), rect.width > 0, rect.height > 0, let parent = pageLayers[page] else { return }
        let layer = imageBox?.layer ?? {
            let made = CAShapeLayer()
            made.anchorPoint = .zero
            // Over the selection's highlight, which is 5, and under the snapshot tool's box.
            made.zPosition = 6
            parent.addSublayer(made)
            imageBox = (page, made)
            return made
        }()
        let accent = NSColor.controlAccentColor.usingColorSpace(.sRGB) ?? .systemBlue
        layer.strokeColor = accent.cgColor
        layer.fillColor = accent.withAlphaComponent(0.15).cgColor
        layer.lineWidth = 2 / max(parent.affineTransform().a.magnitude + parent.affineTransform().b.magnitude, 0.01) / max(scrollView.magnification, 0.01)
        layer.frame = parent.bounds
        layer.path = CGPath(rect: CGRect(x: rect.x, y: rect.y, width: rect.width, height: rect.height), transform: nil)
    }

    /// A drag past the view's edge goes on scrolling with no further events, while it's there. The timer lives only that long.
    private func keepScrollingIfPastTheEdge() {
        guard beyondTheEdge() != .zero else {
            autoscrollTimer?.invalidate()
            autoscrollTimer = nil
            return
        }
        guard autoscrollTimer == nil else { return }
        let timer = Timer(timeInterval: delegateAutoscrollEvery, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.autoscrollStep() }
        }
        RunLoop.main.add(timer, forMode: .common)
        autoscrollTimer = timer
    }

    private func beyondTheEdge() -> NSPoint {
        guard let place = dragInWindow else { return .zero }
        let point = documentView.convert(place, from: nil)
        let view = scrollView.contentView.bounds
        let x = point.x < view.minX ? point.x - view.minX : point.x > view.maxX ? point.x - view.maxX : 0
        let y = point.y < view.minY ? point.y - view.minY : point.y > view.maxY ? point.y - view.maxY : 0
        return NSPoint(x: x, y: y)
    }

    private func autoscrollStep() {
        guard let place = dragInWindow else { return }
        let beyond = beyondTheEdge()
        guard beyond != .zero else { return keepScrollingIfPastTheEdge() }
        let clip = scrollView.contentView
        readerScrolling = true
        defer { readerScrolling = false }
        var origin = clip.bounds.origin
        origin.x += core.autoscrollStep(beyond: beyond.x)
        origin.y += core.autoscrollStep(beyond: beyond.y)
        clip.setBoundsOrigin(clip.constrainBoundsRect(NSRect(origin: origin, size: clip.bounds.size)).origin)
        scrollView.reflectScrolledClipView(clip)
        pointerDragged(atWindow: place)
    }

    /// A place on the first highlighted line or the middle of the page, for QA's check of what the mouse reaches.
    func documentPointOnText() -> NSPoint? {
        guard let page = pageLayers.keys.min(), let layer = pageLayers[page] else { return nil }
        return NSPoint(x: layer.frame.midX, y: layer.frame.midY)
    }

    /// Rust's list: Copy and Select All by their standard selectors, then the layouts, which go to the app's own action as the menu bar's items do.
    func contextMenu() -> NSMenu {
        let menu = NSMenu()
        for entry in core.contextMenu(pane: pane) {
            if entry.id.isEmpty {
                menu.addItem(.separator())
                continue
            }
            let isSystem = !entry.systemAction.isEmpty
            let item = menu.addItem(withTitle: entry.title, action: isSystem ? NSSelectorFromString(entry.systemAction) : #selector(AppDelegate.menuChosen(_:)), keyEquivalent: "")
            item.representedObject = entry.id
            item.state = entry.checked ? .on : .off
        }
        return menu
    }

    private var liveEnd: Timer?

    /// ⌘-scroll: zooms about the point under the pointer, which stays where it is. By Rust's sum and limits, with old tiles stretching until it stops, as in a pinch.
    private func commandScroll(_ event: NSEvent) {
        let points = event.hasPreciseScrollingDeltas ? event.scrollingDeltaY : event.scrollingDeltaY * 10
        let value = core.zoomAfterScroll(current: scrollView.magnification, points: points)
        let inWindow = event.window == nil ? (scrollView.window?.convertPoint(fromScreen: event.locationInWindow) ?? event.locationInWindow) : event.locationInWindow
        setLive(true)
        zooming { scrollView.setMagnification(value, centeredAt: documentView.convert(inWindow, from: nil)) }
        // A wheel says nothing when it stops, so a pause says it.
        liveEnd?.invalidate()
        let timer = Timer(timeInterval: 0.15, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.liveEnd = nil
                self?.setLive(false)
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        liveEnd = timer
    }

    /// What a press anywhere in this pane does first, before it reaches a page: this pane's the one being read.
    func focus() {
        takeKeyboardFromSidebar()
        core.paneFocused(pane: pane)
    }

    /// A press or right-click on a page gives the keyboard to the page when the sidebar's lists have it, so Escape and the plain keys reach Rust (they reach it only through the root view). Find's and the other fields keep it.
    func takeKeyboardFromSidebar() {
        guard let window = scrollView.window, window.firstResponder is NSTableView else { return }
        window.makeFirstResponder(window.contentView)
    }

    /// A zoom by ⌘-scroll waits a moment for the wheel to stop before its pages are drawn sharp: while it does, what's drawn is about to change.
    var zoomSettling: Bool { liveEnd != nil }

    /// The scroller stops below the agent icon, and goes the whole way with none there.
    func setScrollerTop(_ top: CGFloat) {
        thumb.topInset = top
        guard scrollView.scrollerInsets.top != top else { return }
        scrollView.scrollerInsets = NSEdgeInsets(top: top, left: 0, bottom: 0, right: 0)
    }

    var fitForQA: Double { fit }

    /// What the pinch's notifications left, for QA.
    var isLive: Bool { live }

    func windowReady() {
        layoutChanged()
    }

    func windowClosing() {
        closed = true
        NotificationCenter.default.removeObserver(self)
        apply([.clear])
    }

    func layoutChanged() {
        sendViewport()
    }

    /// The room left either side of the pages, for what goes in the margin: beside the widest page there is, so what goes there is clear of every one. The same pages give the same room whatever order they're held in: this once took whichever page a dictionary gave first, which differs from run to run.
    func marginWidth() -> CGFloat {
        guard let widest = pageLayers.values.map(\.frame.width).max() else { return scrollView.bounds.width / 4 }
        return max((scrollView.bounds.width - widest * scrollView.magnification) / 2, 0)
    }

    /// Said when `marginWidth` has changed, so what's laid out in the margin follows it.
    var marginChanged: (() -> Void)?
    /// The reader's own scroll moved the view, which brings the page number back.
    var readerScrolled: (() -> Void)?
    private var toldMargin: CGFloat = -1

    /// Half points are as fine as anything in the margin is placed.
    private func noteMarginIfChanged() {
        let now = (marginWidth() * 2).rounded() / 2
        guard now != toldMargin else { return }
        toldMargin = now
        marginChanged?()
    }

    /// How many device pixels a point is. Fixed at 2 in a quiet run, whatever display this Mac has.
    private var backing: Double {
        isQuiet ? 2 : Double(scrollView.window?.backingScaleFactor ?? 2)
    }

    func sendViewport(byReader: Bool = false) {
        guard !closed, scrollView.window != nil || isQuiet else { return }
        guard !applying else {
            viewportDirty = true
            return
        }
        let bounds = scrollView.contentView.bounds
        // What a fitted page has to fit in. A classic scroller, as with a mouse connected or "always show" set, takes its width from the view: without taking that off, a fitted page is wider than the view, and a scroll bar sits under it for good. Always taken off for that style, shown or not, so its coming and going can't change the fit and bring itself back.
        // No scroller up and down takes any of the width: the thumb lies over the margin.
        let frameWidth = scrollView.frame.width
        guard frameWidth > 0 else { return }
        let ops = core.setViewport(pane: pane, viewport: ViewportInput(x: bounds.minX, y: bounds.minY, width: bounds.width, height: bounds.height, frameWidth: frameWidth, magnification: scrollView.magnification, backing: backing, live: live, scrolledTo: scrolledTo, byReader: byReader))
        apply(ops)
        if byReader { readerScrolled?() }
        if toldZoom != (scrollView.magnification, fit) {
            toldZoom = (scrollView.magnification, fit)
            zoomChanged?()
        }
        noteMarginIfChanged()
        if textOverlay.isActive || textOverlay.hasCommittedOverlays || textOverlay.hasActiveCropHold {
            syncTextEditorOverlay(forceRedraw: false)
        }
    }

    /// There's more from Rust: tiles that have arrived, a change of tab. Called when it says so.
    func drain() {
        guard !closed else { return }
        apply(core.drainOps(pane: pane))
        noteMarginIfChanged()
        if textOverlay.isActive || textOverlay.hasCommittedOverlays || textOverlay.hasActiveCropHold {
            syncTextEditorOverlay(forceRedraw: false)
        }
    }

    private func apply(_ ops: [ReaderOp]) {
        guard !ops.isEmpty else { return }
        applying = true
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for op in ops { apply(op) }
        CATransaction.commit()
        applying = false
        // Moving the document or the view changes the viewport. It goes back once all of it is applied, and says which scroll it has reached. Before saying it's applied, or for a moment everything looks settled on the old view.
        if viewportDirty {
            viewportDirty = false
            sendViewport()
        }
        core.opsApplied(pane: pane)
    }

    private func apply(_ op: ReaderOp) {
        switch op {
        case .clear:
            for layer in pageLayers.values { layer.removeFromSuperlayer() }
            textOverlay.clear()
            tintLayers.removeAll()
            highlightLayers.removeAll()
            highlightRects.removeAll()
            marks.cleared()
            snapshotBox = nil
            imageBox = nil
            for tile in tiles.values { tile.layer.contents = nil }
            pageLayers.removeAll()
            tiles.removeAll()
            tilesOnPage.removeAll()
            activeTileShifts.removeAll()
            releaseAllHeldStaleTiles()
        case let .document(width, height, topRoom, bottomRoom):
            (scrollView.contentView as? CenteringClipView)?.room = (topRoom, bottomRoom)
            // Both thumbs follow the document's frame by its notification, so a new size refreshes each once (a zoom sends one a step); the same size posts
            // none, and the room past the ends may still be new, which the thumb up and down goes by.
            let size = NSSize(width: width, height: height)
            if documentView.frame.size == size {
                thumb.refresh()
                across.refresh()
            }
            documentView.setFrameSize(size)
            viewportDirty = true
        case let .magnify(value):
            if scrollView.magnification != value {
                // About the middle of the view, for a key, a menu or an agent, which have no pointer to go by.
                let clip = scrollView.contentView.bounds
                scrollView.setMagnification(value, centeredAt: NSPoint(x: clip.midX, y: clip.midY))
            }
            viewportDirty = true
        case let .scrollTo(y, seq):
            let clip = scrollView.contentView
            var origin = clip.bounds.origin
            origin.y = y
            clip.setBoundsOrigin(clip.constrainBoundsRect(NSRect(origin: origin, size: clip.bounds.size)).origin)
            scrollView.reflectScrolledClipView(clip)
            scrolledTo = seq
            viewportDirty = true
        case let .scrollAcross(x):
            let clip = scrollView.contentView
            var origin = clip.bounds.origin
            origin.x = x
            clip.setBoundsOrigin(clip.constrainBoundsRect(NSRect(origin: origin, size: clip.bounds.size)).origin)
            scrollView.reflectScrolledClipView(clip)
        case let .showPage(page, x, y, width, height, fit, paperRgb, turns):
            self.fit = fit
            let layer = pageLayers[page] ?? makePageLayer(page)
            // Its own coordinates are PDF points of the page before it's turned. The scale brings them to the document's, so a change of fit moves one transform and no tile, and a turn is the same transform turned about its top left, moved so the turned page's top left is where Rust put it. y runs down here, so a positive angle is clockwise.
            layer.bounds = CGRect(x: 0, y: 0, width: width, height: height)
            let (w, h) = (width * fit, height * fit)
            let offsets: [CGPoint] = [.zero, CGPoint(x: h, y: 0), CGPoint(x: w, y: h), CGPoint(x: 0, y: w)]
            let turn = Int(turns % 4)
            layer.position = CGPoint(x: x + offsets[turn].x, y: y + offsets[turn].y)
            layer.setAffineTransform(CGAffineTransform(rotationAngle: CGFloat(turn) * .pi / 2).scaledBy(x: fit, y: fit))
            layer.backgroundColor = Theme.rgb(paperRgb).cgColor
            applyTint(to: layer, page: page)
            marks.shown(page: page, on: layer)
            syncTextEditorOverlay(forceRedraw: true)
        case let .hidePage(page):
            pageLayers.removeValue(forKey: page)?.removeFromSuperlayer()
            textOverlay.hidePage(page)
            tintLayers.removeValue(forKey: page)
            highlightLayers.removeValue(forKey: page)
            highlightRects.removeValue(forKey: page)
            marks.hidden(page: page)
            if snapshotBox?.page == page { snapshotBox = nil }
            if imageBox?.page == page { imageBox = nil }
            for id in tilesOnPage.removeValue(forKey: page) ?? [] {
                if let tile = tiles.removeValue(forKey: id) { recycle(tile.layer) }
            }
            activeTileShifts.removeValue(forKey: page)
            releaseHeldStaleTiles(page: page)
        case let .attach(id, page, x, y, width, height, surface, rgb, cropWidth, cropHeight, below):
            guard let parent = pageLayers[page] else {
                if surface != 0 { Unmanaged<IOSurfaceRef>.fromOpaque(UnsafeRawPointer(bitPattern: UInt(surface))!).release() }
                return
            }
            let layer = spareLayers.popLast() ?? makeTileLayer()
            layer.frame = CGRect(x: x, y: y, width: width, height: height)
            // Incoming replacement tiles already have the new crop/shift baked in; keep them unshifted on top
            // while held stale tiles remain shifted underneath until release (Astra Round 3 S1).
            let incomingReplacement = textOverlay.isReplacementReadyForHold(page: page, pageLayers: pageLayers)
            if incomingReplacement {
                replacementTileIds[page, default: []].insert(id)
            }
            layer.transform = incomingReplacement
                ? CATransform3DIdentity
                : (activeTileShifts[page].map { CATransform3DMakeTranslation($0.x, $0.y, 0) } ?? CATransform3DIdentity)
            if surface != 0 {
                // One reference, which Rust gave up to us, and now the layer holds what it needs.
                layer.contents = Unmanaged<IOSurfaceRef>.fromOpaque(UnsafeRawPointer(bitPattern: UInt(surface))!).takeRetainedValue()
                layer.contentsRect = CGRect(x: 0, y: 0, width: cropWidth, height: cropHeight)
                layer.backgroundColor = nil
            } else {
                layer.contents = nil
                layer.backgroundColor = rgb.map { Theme.rgb($0).cgColor }
            }
            if below {
                parent.insertSublayer(layer, at: 0)
            } else if let idx = parent.sublayers?.firstIndex(where: { $0.zPosition > 0 }) {
                parent.insertSublayer(layer, at: UInt32(idx))
            } else {
                parent.addSublayer(layer)
            }
            tiles[id] = (layer, page)
            tilesOnPage[page, default: []].append(id)
        case let .detach(id):
            guard let tile = tiles.removeValue(forKey: id) else { return }
            tilesOnPage[tile.page]?.removeAll { $0 == id }
            let wasReplacement = replacementTileIds[tile.page]?.remove(id) != nil
            if textOverlay.isHoldingCrop(page: tile.page) {
                // Keep detached pixels visible beneath incoming replacement tiles so the page never flashes blank (Astra Round 3 S1).
                tile.layer.zPosition = -0.5
                if wasReplacement {
                    tile.layer.transform = CATransform3DIdentity
                }
                heldStaleTileLayers[tile.page, default: []].append((tile.layer, wasReplacement))
                textOverlay.notePageTileDetached(page: tile.page)
            } else {
                textOverlay.notePageTileDetached(page: tile.page)
                recycle(tile.layer)
            }
        case let .highlight(page, rects):
            applyHighlight(page: page, rects: rects)
        case let .snapshotBox(page, rect):
            applySnapshotBox(page: page, rect: rect)
        case let .imageBox(page, rect):
            applyImageBox(page: page, rect: rect)
        case let .marks(pages, rgb, lighten):
            marks.set(pages, rgb: rgb, lighten: lighten, on: pageLayers)
        }
    }

    private func makePageLayer(_ page: UInt32) -> CALayer {
        let layer = CALayer()
        layer.anchorPoint = .zero
        layer.isOpaque = true
        layer.masksToBounds = true
        documentView.layer?.addSublayer(layer)
        pageLayers[page] = layer
        return layer
    }

    private func makeTileLayer() -> CALayer {
        let layer = CALayer()
        layer.isOpaque = true
        layer.contentsGravity = .resize
        layer.anchorPoint = .zero
        // Neighbouring tiles must meet with no line between them.
        layer.edgeAntialiasingMask = []
        layer.magnificationFilter = .linear
        layer.minificationFilter = .linear
        return layer
    }

    /// A layer costs 2 to 6 KiB, so a few are kept and the rest let go.
    private func recycle(_ layer: CALayer) {
        layer.removeFromSuperlayer()
        layer.transform = CATransform3DIdentity
        layer.contents = nil
        layer.backgroundColor = nil
        if spareLayers.count < 64 { spareLayers.append(layer) }
    }

    func zoom(by factor: Double) {
        setZoom(scrollView.magnification * factor)
    }

    /// What the end of a pinch does, and the menu, and `recto qa zoom`.
    func setZoom(_ value: Double) {
        let clip = scrollView.contentView.bounds
        zooming { scrollView.setMagnification(value, centeredAt: NSPoint(x: clip.midX, y: clip.midY)) }
        setLive(false)
    }

    /// **A zoom reaches the page view once, as a whole.** AppKit's `setMagnification(_:centeredAt:)`, and a pinch's step, change the magnification and then
    /// move the view's origin to the point it's about, each with a notification of its own. Told of the first alone, the page view lays its rows out for the
    /// new zoom and moves the view across from where it was before AppKit's move, which then lands on top: a zoom to 3 on the USGS map from the fit left the
    /// view at the page's right edge, where Rust's own zoom (applied inside `apply`, so told once) leaves it on the middle, and the tile shown was 4 MiB
    /// larger (the release candidate's quiet run, 2026-11-16). As in a batch of Rust's ops, what moves is noted and told once, when the zoom is done.
    func zooming(_ change: () -> Void) {
        guard !applying else { return change() }
        applying = true
        change()
        applying = false
        if viewportDirty {
            viewportDirty = false
            sendViewport()
        }
    }

    /// What a scroll does, and what `recto qa scroll` calls.
    func scroll(by points: Double) {
        readerScrolling = true
        defer { readerScrolling = false }
        let clip = scrollView.contentView
        var origin = clip.bounds.origin
        origin.y += points
        clip.setBoundsOrigin(clip.constrainBoundsRect(NSRect(origin: origin, size: clip.bounds.size)).origin)
        scrollView.reflectScrolledClipView(clip)
    }

    /// The thumb across moved, or its strip clicked: the reader's own scroll, to this x.
    private func scroll(acrossTo x: CGFloat) {
        readerScrolling = true
        defer { readerScrolling = false }
        let clip = scrollView.contentView
        clip.setBoundsOrigin(clip.constrainBoundsRect(NSRect(origin: NSPoint(x: x, y: clip.bounds.minY), size: clip.bounds.size)).origin)
        scrollView.reflectScrolledClipView(clip)
    }

    /// The thumb dragged, or its strip clicked above or below it: the reader's own scroll, to there.
    private func thumbMoved(to y: CGFloat) {
        scroll(by: Double(y - scrollView.contentView.bounds.minY))
    }

    /// What QA reads about the layers themselves, as opposed to what Rust thinks it asked for.
    func report() -> [String: Any] {
        ["highlight_layers": highlightLayers.count, "snapshot_box": snapshotBox.map { ["page": $0.page, "x": $0.layer.path?.boundingBox.minX ?? 0, "y": $0.layer.path?.boundingBox.minY ?? 0, "width": $0.layer.path?.boundingBox.width ?? 0, "height": $0.layer.path?.boundingBox.height ?? 0] as [String: Any] } as Any? ?? NSNull(), "image_box": imageBox.map { ["page": $0.page, "x": $0.layer.path?.boundingBox.minX ?? 0, "y": $0.layer.path?.boundingBox.minY ?? 0, "width": $0.layer.path?.boundingBox.width ?? 0, "height": $0.layer.path?.boundingBox.height ?? 0] as [String: Any] } as Any? ?? NSNull(), "highlight_rects": highlightRects.values.map(\.count).reduce(0, +), "cursor": cursorLook, "autoscrolling": autoscrollTimer != nil, "pointer_steps": pointerSteps, "worst_pointer_step_us": worstPointerMicros, "document_width": documentView.frame.width, "view_width": scrollView.contentView.bounds.width, "view_height": scrollView.contentView.bounds.height, "horizontal_scroller": scrollView.scrollerStyle == .legacy && scrollView.horizontalScroller?.isHidden == false, "scroller_top_inset": scrollView.scrollerInsets.top, "scroller_style": scrollView.scrollerStyle == .legacy ? "legacy" : "overlay", "system_scroller_style": NSScroller.preferredScrollerStyle == .legacy ? "legacy" : "overlay", "shot_tint_left": tintRectsForShot(in: scrollView.window?.contentView?.superview ?? documentView)?.rects.map(\.minX).min() ?? 0, "page_gutters": pageGutters(), "page_layers": pageLayers.count, "page_turns": pageLayers.keys.sorted().map { page -> Int in let t = pageLayers[page]!.affineTransform(); return Int((atan2(t.b, t.a) / (.pi / 2)).rounded() + 4) % 4 }, "page_frames_landscape": pageLayers.values.filter { $0.frame.width > $0.frame.height }.count, "tint_layers": tintLayers.count, "tile_layers": tiles.count, "spare_layers": spareLayers.count, "document_height": documentView.frame.height, "scroll_y": scrollView.contentView.bounds.minY, "scroll_x": scrollView.contentView.bounds.minX, "magnification": scrollView.magnification, "thumb": thumb.report, "thumb_across": across.report, "vertical_scroller": scrollView.hasVerticalScroller, "end_room": [(scrollView.contentView as? CenteringClipView)?.room.top ?? 0, (scrollView.contentView as? CenteringClipView)?.room.bottom ?? 0]]
    }
}
