import AppKit
import QuartzCore

/// Sleek Contents | Pages pill switch inside the active sidebar tab row (Edit Mode M2).
/// Purely draws what Rust's `PageEditorView` says and forwards clicks through `UiAction.sidebarTab`.
final class SidebarModeSwitch: FlippedView {
    private let pill = CALayer()
    private let thumb = CALayer()
    private let contentsBtn = NSButton(title: "Contents", target: nil, action: nil)
    private let pagesBtn = NSButton(title: "Pages", target: nil, action: nil)
    private var pagesSelected = false
    private var contentsTitle = "Contents"
    private var pagesTitle = "Pages"
    var onSelect: ((Bool) -> Void)?

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        for part in [pill, thumb] {
            part.actions = ["position": NSNull(), "bounds": NSNull(), "backgroundColor": NSNull()]
            layer?.addSublayer(part)
        }
        pill.cornerRadius = 6
        thumb.cornerRadius = 5
        for (btn, tag) in [(contentsBtn, 0), (pagesBtn, 1)] {
            btn.isBordered = false
            btn.tag = tag
            btn.target = self
            btn.action = #selector(chosen(_:))
            addSubview(btn)
        }
        applyLook()
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func show(pages: Bool, contentsTitle: String, pagesTitle: String) {
        pagesSelected = pages
        self.contentsTitle = contentsTitle
        self.pagesTitle = pagesTitle
        applyLook()
        needsLayout = true
    }

    func applyLook() {
        pill.backgroundColor = Theme.pill.cg
        thumb.backgroundColor = Theme.rowActive.cg
        let activeAttrs: [NSAttributedString.Key: Any] = [
            .foregroundColor: Theme.textStrong.ns,
            .font: NSFont.systemFont(ofSize: 11.5, weight: .semibold),
        ]
        let quietAttrs: [NSAttributedString.Key: Any] = [
            .foregroundColor: Theme.textQuiet.ns,
            .font: NSFont.systemFont(ofSize: 11.5, weight: .medium),
        ]
        contentsBtn.attributedTitle = NSAttributedString(string: contentsTitle, attributes: pagesSelected ? quietAttrs : activeAttrs)
        pagesBtn.attributedTitle = NSAttributedString(string: pagesTitle, attributes: pagesSelected ? activeAttrs : quietAttrs)
    }

    override func layout() {
        super.layout()
        let inset: CGFloat = 12
        let w = max(bounds.width - inset * 2, 40)
        let h: CGFloat = 22
        let y: CGFloat = 2
        pill.frame = NSRect(x: inset, y: y, width: w, height: h)
        let half = w / 2
        thumb.frame = NSRect(x: inset + (pagesSelected ? half : 0) + 2, y: y + 2, width: max(half - 4, 10), height: h - 4)
        contentsBtn.frame = NSRect(x: inset, y: y, width: half, height: h)
        pagesBtn.frame = NSRect(x: inset + half, y: y, width: half, height: h)
    }

    @objc private func chosen(_ sender: NSButton) {
        onSelect?(sender.tag == 1)
    }
}

/// One virtualized sidebar page thumbnail card: crisp aspect-ratio paper placeholder + rendered CGImage +
/// active/selection accent ring + page label. Never retains raw BGRA `Data`, `PageThumbRow`, or strong `CGImage`
/// copies beyond its live layer contents (Astra M2 B1).
final class PageThumbCell: NSView {
    private let card = CALayer()
    private let imageLayer = CALayer()
    private let badge = TextLine()
    private let currentDot = CALayer()
    private(set) var isSelected = false
    private var isCurrent = false
    private var isBlank = false
    private var labelText = ""
    private var aspectRatio: CGFloat = 0.77
    private(set) var shownImageId: UInt64 = 0

    override var isFlipped: Bool { true }

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        for part in [card, imageLayer, currentDot] {
            part.actions = ["position": NSNull(), "bounds": NSNull(), "backgroundColor": NSNull(), "borderColor": NSNull(), "borderWidth": NSNull(), "contents": NSNull(), "hidden": NSNull()]
        }
        card.cornerRadius = 5
        card.shadowColor = NSColor.black.cgColor
        card.shadowOpacity = 0.14
        card.shadowRadius = 3
        card.shadowOffset = CGSize(width: 0, height: -1)
        imageLayer.cornerRadius = 4
        imageLayer.masksToBounds = true
        imageLayer.contentsGravity = .resizeAspect
        currentDot.cornerRadius = 3
        layer?.addSublayer(card)
        card.addSublayer(imageLayer)
        layer?.addSublayer(currentDot)
        addSubview(badge)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override func prepareForReuse() {
        super.prepareForReuse()
        imageLayer.contents = nil
        shownImageId = 0
        isSelected = false
        isCurrent = false
        isBlank = false
        labelText = ""
    }

    func clearImage() {
        imageLayer.contents = nil
        shownImageId = 0
    }

    func show(row: PageThumbRow, image: CGImage?, focused: Bool) {
        isSelected = row.selected
        isCurrent = row.current
        isBlank = row.isBlank
        labelText = row.label
        aspectRatio = CGFloat(row.aspectRatio)
        shownImageId = (row.isBlank || image == nil) ? 0 : row.imageId
        imageLayer.contents = row.isBlank ? nil : image
        applyLook(focused: focused)
        needsLayout = true
        setAccessibilityElement(true)
        setAccessibilityRole(.row)
        setAccessibilityLabel("Page \(row.label)")
    }

    func applyLook(focused: Bool) {
        // Paper card background matches theme in light & dark mode; blank pages draw clean paper directly.
        card.backgroundColor = (Theme.dark ? NSColor(calibratedWhite: 0.18, alpha: 1.0) : NSColor.white).cgColor
        if isSelected {
            card.borderWidth = focused ? 2.5 : 2.0
            card.borderColor = focused ? Theme.accent.cg : Theme.accent.ns.withAlphaComponent(0.65).cgColor
        } else if isCurrent {
            card.borderWidth = 1.5
            card.borderColor = Theme.accent.ns.withAlphaComponent(0.55).cgColor
        } else {
            card.borderWidth = 0.75
            card.borderColor = Theme.hairline.cg
        }
        currentDot.isHidden = !isCurrent
        currentDot.backgroundColor = Theme.accent.cg
        let labelColor = (isSelected || isCurrent) ? Theme.accent : Theme.textQuiet
        let weight: NSFont.Weight = (isSelected || isCurrent) ? .semibold : .regular
        badge.set(labelText, font: .monospacedDigitSystemFont(ofSize: 11, weight: weight), color: labelColor.ns, alignment: .center)
    }

    override func layout() {
        super.layout()
        let labelHeight: CGFloat = 18
        let topPad: CGFloat = 6
        let bottomPad: CGFloat = 4
        let maxW = max(bounds.width - 28, 44)
        let maxH = max(bounds.height - topPad - bottomPad - labelHeight, 44)
        let ratio = max(aspectRatio, 0.05)
        var cardW = maxW
        var cardH = maxW / ratio
        if cardH > maxH {
            cardH = maxH
            cardW = maxH * ratio
        }
        let cardX = floor((bounds.width - cardW) / 2)
        let cardY = floor(topPad + (maxH - cardH) / 2)
        card.frame = NSRect(x: cardX, y: cardY, width: cardW, height: cardH)
        imageLayer.frame = card.bounds.insetBy(dx: 0.5, dy: 0.5)
        badge.frame = NSRect(x: 8, y: min(card.frame.maxY + 4, bounds.height - labelHeight - 2), width: bounds.width - 16, height: labelHeight)
        currentDot.frame = NSRect(x: max(cardX - 9, 3), y: floor(cardY + cardH / 2 - 3), width: 6, height: 6)
    }
}

/// Dedicated first-responder thumbnail table so PowerPoint-style `⌘C`, `⌘V`, `⌘A`, ↑/↓, Delete, Escape,
/// drag-and-drop reorder, and external PDF drops work without stealing focus from text fields or page text.
final class PageThumbTable: NSTableView {
    static let internalDragType = NSPasteboard.PasteboardType("com.rectopdf.page-drag")
    var onFocusChanged: ((Bool) -> Void)?
    var onClickRow: ((Int, NSEvent.ModifierFlags) -> Void)?
    var shouldDeferClick: ((Int) -> Bool)?
    var onKey: ((String, Bool) -> Bool)?
    var onCopy: (() -> Void)?
    var onPaste: (() -> Void)?
    var onSelectAll: (() -> Void)?
    var onCanCopy: (() -> Bool)?
    var onCanPaste: (() -> Bool)?
    var onCanSelectAll: (() -> Bool)?
    var menuForRow: ((Int) -> NSMenu?)?
    var didStartDrag = false

    override var acceptsFirstResponder: Bool { true }

    override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        if ok { onFocusChanged?(true) }
        return ok
    }

    override func resignFirstResponder() -> Bool {
        let ok = super.resignFirstResponder()
        if ok { onFocusChanged?(false) }
        return ok
    }

    override func mouseDown(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        let clicked = row(at: point)
        let flags = event.modifierFlags
        let plain = !flags.contains(.shift) && !flags.contains(.command)
        let deferClick = clicked >= 0 && plain && (shouldDeferClick?(clicked) ?? false)
        didStartDrag = false
        if clicked >= 0 {
            window?.makeFirstResponder(self)
            if !deferClick {
                onClickRow?(clicked, flags)
            }
        }
        super.mouseDown(with: event)
        if deferClick, !didStartDrag {
            onClickRow?(clicked, flags)
        }
    }

    override func keyDown(with event: NSEvent) {
        let shift = event.modifierFlags.contains(.shift)
        let hasCmd = event.modifierFlags.contains(.command) || event.modifierFlags.contains(.control)
        if !hasCmd {
            switch event.specialKey {
            case .upArrow?:
                if onKey?("up", shift) == true { return }
            case .downArrow?:
                if onKey?("down", shift) == true { return }
            case .delete?, .deleteForward?, .backspace?:
                if onKey?("delete", false) == true { return }
            default:
                if event.keyCode == 53, onKey?("escape", false) == true { return }
                if (event.keyCode == 51 || event.keyCode == 117), onKey?("delete", false) == true { return }
            }
        }
        super.keyDown(with: event)
    }

    @objc func copy(_ sender: Any?) { onCopy?() }
    @objc func paste(_ sender: Any?) { onPaste?() }
    override func selectAll(_ sender: Any?) { onSelectAll?() }

    override func validateUserInterfaceItem(_ item: NSValidatedUserInterfaceItem) -> Bool {
        switch item.action {
        case #selector(copy(_:)):
            return onCanCopy?() ?? false
        case #selector(paste(_:)):
            return onCanPaste?() ?? false
        case #selector(selectAll(_:)):
            return onCanSelectAll?() ?? false
        default:
            return super.validateUserInterfaceItem(item)
        }
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let clicked = row(at: convert(event.locationInWindow, from: nil))
        guard clicked >= 0 else { return nil }
        window?.makeFirstResponder(self)
        return menuForRow?(clicked)
    }
}

/// Process-local drag authentication binding a local page-thumbnail drag session to its originating tab,
/// map version, and a fresh random UUID nonce so external pasteboard strings can never forge a transfer (Astra M5 S7).
@MainActor final class PageDragAuth {
    static let shared = PageDragAuth()
    private var active: (nonce: String, tab: UInt32, mapVersion: UInt64)?

    func begin(tab: UInt32, mapVersion: UInt64) -> String {
        let nonce = UUID().uuidString
        active = (nonce, tab, mapVersion)
        return "\(tab):\(mapVersion):\(nonce)"
    }

    func end() {
        active = nil
    }

    func verify(_ raw: String) -> (tab: UInt32, mapVersion: UInt64)? {
        guard let cur = active else { return nil }
        let parts = raw.split(separator: ":")
        guard parts.count >= 3,
              let tab = UInt32(parts[0]),
              let ver = UInt64(parts[1]),
              String(parts[2]) == cur.nonce,
              tab == cur.tab,
              ver == cur.mapVersion
        else { return nil }
        return (tab, ver)
    }
}

/// One shared byte-accounted host CGImage LRU (capped at 4 MiB so Rust ≤ 4 MiB + Host ≤ 4 MiB ≤ 8 MiB combined)
/// reused across ALL three host image consumers: sidebar thumbnails, Central Page Overview Grid, AND the single
/// active Crop live-reveal backdrop (Astra M5 S8 + Round 1 B2).
@MainActor final class SharedThumbImageCache {
    static let maxHostImageBytes = 4 * 1024 * 1024
    static let shared = SharedThumbImageCache()

    private struct CachedImage {
        let image: CGImage
        let bytes: Int
        var tick: UInt64
    }

    private struct EvictionObserver {
        weak var owner: AnyObject?
        let cb: (UInt64) -> Void
    }

    private var entries: [UInt64: CachedImage] = [:]
    private var revealImageId: UInt64?
    private var evictionObservers: [ObjectIdentifier: EvictionObserver] = [:]
    private(set) var totalBytes: Int = 0
    private var tick: UInt64 = 0
    var count: Int { entries.count }

    /// Exact byte size currently held by the active Crop reveal image inside the shared 4 MiB host budget.
    var revealBytes: Int {
        guard let rid = revealImageId else { return 0 }
        return entries[rid]?.bytes ?? 0
    }

    func registerEvictionObserver(owner: AnyObject, _ cb: @escaping (UInt64) -> Void) {
        evictionObservers[ObjectIdentifier(owner)] = EvictionObserver(owner: owner, cb: cb)
    }

    func unregisterEvictionObserver(owner: AnyObject) {
        evictionObservers.removeValue(forKey: ObjectIdentifier(owner))
    }

    private func notifyEvicted(_ id: UInt64) {
        evictionObservers = evictionObservers.filter { $0.value.owner != nil }
        for obs in evictionObservers.values {
            obs.cb(id)
        }
    }

    func clear() {
        let ids = Array(entries.keys)
        entries.removeAll(keepingCapacity: false)
        revealImageId = nil
        totalBytes = 0
        for id in ids { notifyEvicted(id) }
    }

    /// Drops sidebar/grid images while preserving an active Crop live-reveal image (Astra Round 1 S3).
    func clearSidebar() {
        let evictedIds = entries.keys.filter { $0 != revealImageId }
        if let rid = revealImageId, let kept = entries[rid] {
            entries = [rid: kept]
            totalBytes = kept.bytes
        } else {
            entries.removeAll(keepingCapacity: false)
            revealImageId = nil
            totalBytes = 0
        }
        for id in evictedIds { notifyEvicted(id) }
    }

    func cachedRevealImage(id: UInt64) -> CGImage? {
        guard id != 0, revealImageId == id, var hit = entries[id] else { return nil }
        tick &+= 1
        hit.tick = tick
        entries[id] = hit
        return hit.image
    }

    /// Stores the single active Crop live-reveal image inside the shared 4 MiB host budget, evicting oldest
    /// sidebar/grid thumbnails first and invalidating their layer contents so total retained host image memory
    /// never exceeds 4 MiB (Astra Round 1 B2 + Round 2 B2).
    func storeReveal(imageId: UInt64, image: CGImage, bytes: Int) -> CGImage? {
        guard bytes > 0, bytes <= Self.maxHostImageBytes else { return nil }
        clearReveal()
        var evictedIds: [UInt64] = []
        while totalBytes + bytes > Self.maxHostImageBytes,
              let oldest = entries.min(by: { $0.value.tick < $1.value.tick })?.key {
            if let removed = entries.removeValue(forKey: oldest) {
                totalBytes = max(totalBytes - removed.bytes, 0)
            }
            evictedIds.append(oldest)
        }
        for id in evictedIds { notifyEvicted(id) }
        guard totalBytes + bytes <= Self.maxHostImageBytes else { return nil }
        tick &+= 1
        entries[imageId] = CachedImage(image: image, bytes: bytes, tick: tick)
        revealImageId = imageId
        totalBytes += bytes
        return image
    }

    /// Clears the active reveal image (optionally scoped to `ifMatches` so non-reading comparison panes never clear
    /// the reading pane's reveal image — Astra Round 2 S6).
    func clearReveal(ifMatches expectedId: UInt64? = nil) {
        guard let rid = revealImageId else { return }
        if let expectedId, rid != expectedId { return }
        if let removed = entries.removeValue(forKey: rid) {
            totalBytes = max(totalBytes - removed.bytes, 0)
        }
        revealImageId = nil
        notifyEvicted(rid)
    }

    func image(for row: PageThumbRow, onEvict: ((UInt64) -> Void)? = nil) -> CGImage? {
        guard !row.isBlank, row.imageId != 0 else { return nil }
        if var hit = entries[row.imageId] {
            tick &+= 1
            hit.tick = tick
            entries[row.imageId] = hit
            return hit.image
        }
        guard !row.bgra.isEmpty, row.widthPx > 0, row.heightPx > 0 else { return nil }
        let w = Int(row.widthPx)
        let h = Int(row.heightPx)
        let bytes = w * h * 4
        guard bytes <= Self.maxHostImageBytes, row.bgra.count >= bytes else { return nil }
        let data = Data(row.bgra.prefix(bytes)) as CFData
        guard let provider = CGDataProvider(data: data),
              let cs = CGColorSpace(name: CGColorSpace.sRGB),
              let img = CGImage(
                  width: w,
                  height: h,
                  bitsPerComponent: 8,
                  bitsPerPixel: 32,
                  bytesPerRow: w * 4,
                  space: cs,
                  bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue),
                  provider: provider,
                  decode: nil,
                  shouldInterpolate: true,
                  intent: .defaultIntent
              )
        else { return nil }
        while totalBytes + bytes > Self.maxHostImageBytes,
              let oldest = entries.filter({ $0.key != revealImageId }).min(by: { $0.value.tick < $1.value.tick })?.key {
            if let removed = entries.removeValue(forKey: oldest) {
                totalBytes = max(totalBytes - removed.bytes, 0)
            }
            onEvict?(oldest)
            notifyEvicted(oldest)
        }
        guard totalBytes + bytes <= Self.maxHostImageBytes else { return nil }
        tick &+= 1
        entries[row.imageId] = CachedImage(image: img, bytes: bytes, tick: tick)
        totalBytes += bytes
        return img
    }
}

/// Virtualized sidebar thumbnail strip controller. All policy, selection, drag math, and Rust LRU limits live in Rust;
/// shares one 4 MiB host CGImage cache with PageGridPane and Crop reveal so combined Rust + Host <= 8 MiB (Astra M2 B1 + M5 S8 + Round 1 B2).
@MainActor final class PageThumbnailsPane: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    static let defaultRowHeight: CGFloat = 240

    private var sidebarWidth: CGFloat = 272
    private var sampleAspect: CGFloat = 0.773
    private var sampledMapKey: (UInt32, UInt64) = (0, 0)
    private var lastAppliedRowHeight: CGFloat = 240
    private var lastRequestedEdge: UInt16 = 256

    let scroll = NSScrollView()
    let table = PageThumbTable()
    let thumb = ThumbView()
    let imageCache = SharedThumbImageCache.shared
    var pausedForGrid = false
    private let core: AppCore
    var performAction: ((String) -> Void)?
    var canPerformAction: ((String) -> Bool)?
    var beforePaste: (() -> Void)?

    private(set) var model = PageEditorView(
        pagesTab: false,
        hasOutline: false,
        editMode: false,
        tabId: 0,
        pageCount: 0,
        currentPage: 0,
        activePage: 0,
        selectedCount: 0,
        focused: false,
        caps: PageEditorCaps(canEdit: false, canCopy: false, canPaste: false, canDelete: false, canMoveUp: false, canMoveDown: false, thumbsVisible: false),
        labels: PageEditorLabels(undoTitle: "Undo", redoTitle: "Redo", editModeTitle: "Edit PDF", contentsTabTitle: "Contents", pagesTabTitle: "Pages"),
        mapVersion: 0,
        thumbGeneration: 0,
        version: 0
    )
    private var lastGeneration: UInt64 = 0
    private var lastTabId: UInt32 = 0
    private var contextPage: UInt32 = 0

    init(core: AppCore) {
        self.core = core
        super.init()
        scroll.documentView = table
        scroll.automaticallyAdjustsContentInsets = false
        scroll.hasVerticalScroller = false
        scroll.hasHorizontalScroller = false
        scroll.drawsBackground = false
        scroll.contentView.drawsBackground = false
        table.addTableColumn(NSTableColumn(identifier: .init("thumb")))
        table.headerView = nil
        table.backgroundColor = .clear
        table.style = .plain
        table.intercellSpacing = .zero
        table.selectionHighlightStyle = .none
        table.gridStyleMask = []
        table.allowsEmptySelection = true
        table.rowHeight = Self.defaultRowHeight
        table.dataSource = self
        table.delegate = self
        table.registerForDraggedTypes([PageThumbTable.internalDragType, .fileURL])
        // S7: Advertise BOTH `.move` (within-tab reorder) and `.copy` (cross-tab transfer onto sidebar tab row).
        table.setDraggingSourceOperationMask([.move, .copy], forLocal: true)

        table.onFocusChanged = { [weak self] focused in
            MainActor.assumeIsolated {
                guard let self else { return }
                _ = self.core.act(action: .thumbFocus(focused: focused))
            }
        }
        table.shouldDeferClick = { [weak self] row in
            MainActor.assumeIsolated {
                guard let self, self.model.selectedCount > 1 else { return false }
                return (self.table.view(atColumn: 0, row: row, makeIfNecessary: false) as? PageThumbCell)?.isSelected ?? false
            }
        }
        table.onClickRow = { [weak self] row, flags in
            MainActor.assumeIsolated {
                guard let self else { return }
                _ = self.core.act(action: .thumbClick(page: UInt32(row), shift: flags.contains(.shift), cmd: flags.contains(.command)))
            }
        }
        table.onKey = { [weak self] key, shift in
            MainActor.assumeIsolated {
                guard let self else { return false }
                _ = self.core.act(action: .thumbKey(key: key, shift: shift))
                return true
            }
        }
        table.onCopy = { [weak self] in self?.performAction?("edit.copy") }
        table.onPaste = { [weak self] in self?.performAction?("edit.paste") }
        table.onSelectAll = { [weak self] in self?.performAction?("edit.select_all") }
        table.onCanCopy = { [weak self] in self?.canPerformAction?("edit.copy") ?? (self?.model.caps.canCopy ?? false) }
        table.onCanPaste = { [weak self] in self?.canPerformAction?("edit.paste") ?? (self?.model.caps.canPaste ?? false) }
        table.onCanSelectAll = { [weak self] in (self?.model.pageCount ?? 0) > 0 }
        table.menuForRow = { [weak self] row in self?.buildContextMenu(row: row) }

        thumb.list = "pages"
        thumb.attach(to: scroll)
        scroll.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(self, selector: #selector(scrolled), name: NSView.boundsDidChangeNotification, object: scroll.contentView)
        imageCache.registerEvictionObserver(owner: self) { [weak self] evictedId in
            guard let self else { return }
            self.table.enumerateAvailableRowViews { [self] _, r in
                if let cell = self.table.view(atColumn: 0, row: r, makeIfNecessary: false) as? PageThumbCell, cell.shownImageId == evictedId {
                    cell.clearImage()
                }
            }
        }
    }

    private func clearHostImages() {
        imageCache.clearSidebar()
        table.enumerateAvailableRowViews { [self] _, row in
            (table.view(atColumn: 0, row: row, makeIfNecessary: false) as? PageThumbCell)?.clearImage()
        }
    }

    private func imageFor(row: PageThumbRow) -> CGImage? {
        imageCache.image(for: row) { [weak self] evictedId in
            guard let self else { return }
            self.table.enumerateAvailableRowViews { [self] _, r in
                if let cell = self.table.view(atColumn: 0, row: r, makeIfNecessary: false) as? PageThumbCell, cell.shownImageId == evictedId {
                    cell.clearImage()
                }
            }
        }
    }

    func update() {
        let next = pageEditorView(core: core)
        let prevActive = model.activePage
        let prevCurrent = model.currentPage
        let prevTab = model.tabId
        let wasVisible = model.caps.thumbsVisible
        let needsReload = next.pageCount != model.pageCount || next.tabId != model.tabId || next.caps.thumbsVisible != wasVisible
        if next.thumbGeneration != lastGeneration || next.tabId != lastTabId || !next.caps.thumbsVisible {
            clearHostImages()
            lastGeneration = next.thumbGeneration
            lastTabId = next.tabId
        }
        model = next
        if needsReload {
            table.reloadData()
        }
        guard next.caps.thumbsVisible else { return }
        let becameVisible = !wasVisible || next.tabId != prevTab
        if becameVisible || next.activePage != prevActive || next.currentPage != prevCurrent {
            let target = (becameVisible || next.activePage != prevActive) ? Int(next.activePage) : Int(next.currentPage)
            if target >= 0, target < table.numberOfRows {
                table.scrollRowToVisible(target)
            }
        }
        refreshVisibleCells()
        thumb.refresh()
    }

    func qaClick(page: UInt32, shift: Bool, cmd: Bool) {
        table.window?.makeFirstResponder(table)
        _ = core.act(action: .thumbFocus(focused: true))
        _ = core.act(action: .thumbClick(page: page, shift: shift, cmd: cmd))
    }

    func appearanceChanged() {
        clearHostImages()
        thumb.refresh()
        refreshVisibleCells()
    }

    private func desiredRowHeight() -> CGFloat {
        let cardW = max(sidebarWidth - 28, 60)
        let clampedAspect = min(max(sampleAspect, 0.62), 1.55)
        let cardH = min(max(cardW / clampedAspect, 96), min(cardW * 1.48, 390))
        return ceil(cardH + 28)
    }

    /// Computes crisp Retina thumbnail resolution bounded strictly within the remaining 4 MiB host image cache
    /// (subtracting any active Crop reveal image so visible thumbnails never starve — Rule 1 + Astra Round 2 S1).
    private func adaptiveMaxEdgePx(requestedCount: Int) -> UInt16 {
        let backing = table.window?.backingScaleFactor ?? 2.0
        let cardW = max(sidebarWidth - 28, 60)
        let cardH = max(lastAppliedRowHeight - 28, 60)
        let wanted = ceil(max(cardW, cardH) * backing)
        let slots = max(requestedCount, 1) + 1
        let remainingHostBytes = max(SharedThumbImageCache.maxHostImageBytes - imageCache.revealBytes, 256 * 1024)
        let budgetCap = floor(sqrt(Double(remainingHostBytes) / (4.0 * Double(slots))))
        let clamped = min(wanted, min(budgetCap, 480))
        // Round DOWN to 32 px steps (never up!) and respect Rust's `MIN_THUMBNAIL_EDGE = 16` (Astra M1).
        let floored = floor(clamped / 32.0) * 32.0
        return UInt16(max(min(floored, 480.0), 16.0))
    }

    private func applyRowHeightIfNeeded() {
        let nextH = desiredRowHeight()
        guard abs(nextH - lastAppliedRowHeight) >= 1.0 else { return }
        let anchorRow = table.rows(in: table.visibleRect).location
        lastAppliedRowHeight = nextH
        // Uniform `rowHeight` + `reloadData()` updates visible row views in O(visible) without scanning all 200,000 rows (Astra M2).
        table.rowHeight = nextH
        table.reloadData()
        if anchorRow >= 0 && anchorRow < table.numberOfRows {
            table.scrollRowToVisible(anchorRow)
        }
    }

    func resize(width: CGFloat) {
        let clampedW = max(width, 120)
        let widthChanged = abs(clampedW - sidebarWidth) >= 0.5
        sidebarWidth = clampedW
        if let col = table.tableColumns.first { col.width = clampedW }
        applyRowHeightIfNeeded()
        if widthChanged && model.caps.thumbsVisible {
            refreshVisibleCells()
        }
        thumb.refresh()
    }

    @objc private func scrolled() {
        refreshVisibleCells()
        thumb.refresh()
    }

    /// Pulls ONLY visible rows (bounded <= 64 by Rust) and paints cached BGRA bitmaps cleanly on main.
    func refreshVisibleCells() {
        guard !pausedForGrid, model.caps.thumbsVisible, model.pageCount > 0 else { return }
        var visible = table.rows(in: table.visibleRect)
        if visible.length == 0 {
            visible = NSRange(location: 0, length: min(Int(model.pageCount), 8))
        }
        let first = UInt32(max(visible.location, 0))
        let count = UInt32(min(visible.length + 2, Int(model.pageCount) - Int(first)))
        guard count > 0 else { return }
        let edge = adaptiveMaxEdgePx(requestedCount: Int(count))
        lastRequestedEdge = edge
        let rows = pageEditorThumbs(core: core, first: first, count: count, maxEdge: edge)
        // Sample document aspect ratio ONCE per `(tabId, mapVersion)` so scrolling mixed documents never jumps geometry (Astra M2).
        let mapKey = (model.tabId, model.mapVersion)
        if sampledMapKey != mapKey,
           let tallestAspect = rows.compactMap({ ($0.aspectRatio.isFinite && $0.aspectRatio > 0.05) ? CGFloat($0.aspectRatio) : nil }).min()
        {
            sampledMapKey = mapKey
            if abs(tallestAspect - sampleAspect) > 0.04 {
                sampleAspect = tallestAspect
                applyRowHeightIfNeeded()
            }
        }
        let totalRows = table.numberOfRows
        for row in rows {
            let img = imageFor(row: row)
            let idx = Int(row.index)
            if idx >= 0, idx < totalRows, let cell = table.view(atColumn: 0, row: idx, makeIfNecessary: false) as? PageThumbCell {
                cell.show(row: row, image: img, focused: model.focused)
            }
        }
    }

    private func buildContextMenu(row: Int) -> NSMenu? {
        let entries = pageEditorContextMenu(core: core, page: UInt32(row))
        if entries.isEmpty { return nil }
        contextPage = UInt32(row)
        let menu = NSMenu()
        for entry in entries {
            if entry.id.isEmpty {
                menu.addItem(.separator())
            } else {
                let item = menu.addItem(withTitle: entry.title, action: #selector(contextChosen(_:)), keyEquivalent: "")
                item.target = self
                item.representedObject = entry.id
            }
        }
        return menu
    }

    @objc private func contextChosen(_ sender: NSMenuItem) {
        guard let id = sender.representedObject as? String else { return }
        if id == "thumb.paste" { beforePaste?() }
        _ = core.act(action: .thumbContext(page: contextPage, id: id))
    }

    private func parseInternalDrag(_ pb: NSPasteboard) -> (tab: UInt32, mapVersion: UInt64)? {
        guard let raw = pb.string(forType: PageThumbTable.internalDragType) else { return nil }
        return PageDragAuth.shared.verify(raw)
    }

    // MARK: NSTableViewDataSource & Drag-and-Drop

    func numberOfRows(in tableView: NSTableView) -> Int {
        model.caps.thumbsVisible ? Int(model.pageCount) : 0
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        let id = NSUserInterfaceItemIdentifier("pageThumb")
        let cell = tableView.makeView(withIdentifier: id, owner: self) as? PageThumbCell ?? {
            let made = PageThumbCell(frame: .zero)
            made.identifier = id
            return made
        }()
        if !pausedForGrid {
            let fetched = pageEditorThumbs(core: core, first: UInt32(row), count: 1, maxEdge: lastRequestedEdge)
            if let item = fetched.first {
                let img = imageFor(row: item)
                cell.show(row: item, image: img, focused: model.focused)
            }
        }
        return cell
    }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool { false }

    func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int) -> (any NSPasteboardWriting)? {
        guard model.editMode && model.caps.canEdit else { return nil }
        let item = NSPasteboardItem()
        let token = PageDragAuth.shared.begin(tab: model.tabId, mapVersion: model.mapVersion)
        item.setString("\(token):\(row)", forType: PageThumbTable.internalDragType)
        return item
    }

    func tableView(_ tableView: NSTableView, draggingSession session: NSDraggingSession, willBeginAt screenPoint: NSPoint, forRowIndexes rowIndexes: IndexSet) {
        table.didStartDrag = true
    }

    func tableView(_ tableView: NSTableView, draggingSession session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation) {
        PageDragAuth.shared.end()
    }

    func tableView(_ tableView: NSTableView, validateDrop info: any NSDraggingInfo, proposedRow row: Int, proposedDropOperation dropOperation: NSTableView.DropOperation) -> NSDragOperation {
        guard model.editMode && model.caps.canEdit else { return [] }
        let pb = info.draggingPasteboard
        if let drag = parseInternalDrag(pb) {
            guard drag.tab == model.tabId && drag.mapVersion == model.mapVersion else { return [] }
            tableView.setDropRow(row, dropOperation: .above)
            return .move
        }
        // External PDFs and PNG/JPEG images insert ONLY on explicit between-page gap drops (`.above`); `.on` drops fall through to RootView (Astra M2 SF5 + M5).
        if dropOperation == .above,
           let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL],
           urls.contains(where: { Self.isInsertableDropURL($0) }) {
            return .copy
        }
        return []
    }

    private static func isInsertableDropURL(_ url: URL) -> Bool {
        let ext = url.pathExtension.lowercased()
        return ext == "pdf" || ext == "png" || ext == "jpg" || ext == "jpeg"
    }

    func tableView(_ tableView: NSTableView, acceptDrop info: any NSDraggingInfo, row: Int, dropOperation: NSTableView.DropOperation) -> Bool {
        guard model.editMode && model.caps.canEdit else { return false }
        let pb = info.draggingPasteboard
        if let drag = parseInternalDrag(pb) {
            guard drag.tab == model.tabId && drag.mapVersion == model.mapVersion else { return false }
            _ = core.act(action: .thumbDragMove(tab: drag.tab, mapVersion: drag.mapVersion, gap: UInt32(max(row, 0))))
            return true
        }
        if dropOperation == .above,
           let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL],
           let dropped = urls.first(where: { Self.isInsertableDropURL($0) }) {
            _ = core.act(action: .thumbDropPdf(path: dropped.path, gap: UInt32(max(row, 0))))
            return true
        }
        return false
    }

    func report() -> [String: Any] {
        [
            "pages_tab": model.pagesTab,
            "thumbs_visible": model.caps.thumbsVisible,
            "edit_mode": model.editMode,
            "page_count": Int(model.pageCount),
            "current_page": Int(model.currentPage),
            "active_page": Int(model.activePage),
            "selected_count": Int(model.selectedCount),
            "focused": model.focused,
            "can_paste": model.caps.canPaste,
            "undo_title": model.labels.undoTitle,
            "redo_title": model.labels.redoTitle,
            "cached_images": imageCache.count,
            "cached_bytes": imageCache.totalBytes,
        ]
    }
}
