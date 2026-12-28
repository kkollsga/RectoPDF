import AppKit
import QuartzCore

/// Lightweight virtualized multi-column central Page Overview Grid (Edit Mode M5; `view --grid`).
/// - Created lazily ONLY when `pageGrid == true` and released completely (`0 B`) when toggled off!
/// - Reuses Rust's `pageEditorView(core:)` / `pageEditorThumbs(core:first:count:maxEdge:)` and enforces
///   a bounded ≤ 8 MiB `CGImage` LRU cache.
/// - Supports click, Shift-range, ⌘-toggle multi-select, double-click to jump & close grid, Delete key in Edit Mode,
///   and right-click context menu.
@MainActor final class PageGridPane: NSObject {
    let scrollView = NSScrollView()
    private let contentView = GridContentView()
    private let core: AppCore
    private let imageCache: SharedThumbImageCache
    private var model: PageEditorView
    private var cells: [UInt32: PageGridCard] = [:]
    private var contextPage: UInt32 = 0
    var onCloseGrid: (() -> Void)?

    private static let maxEdgePx: UInt16 = 220
    private static let cellWidth: CGFloat = 156
    private static let cellHeight: CGFloat = 198
    private static let gap: CGFloat = 18
    private static let padding: CGFloat = 24

    init(core: AppCore, imageCache: SharedThumbImageCache) {
        self.core = core
        self.imageCache = imageCache
        self.model = pageEditorView(core: core)
        super.init()

        scrollView.documentView = contentView
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = false
        scrollView.scrollerStyle = .overlay
        scrollView.drawsBackground = true
        scrollView.backgroundColor = Theme.margin.ns
        scrollView.contentView.postsBoundsChangedNotifications = true
        contentView.wantsLayer = true
        contentView.onKey = { [weak self] key, shift in
            self?.handleKey(key, shift: shift) ?? false
        }

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(viewportChanged),
            name: NSView.boundsDidChangeNotification,
            object: scrollView.contentView
        )
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(viewportChanged),
            name: NSView.frameDidChangeNotification,
            object: scrollView
        )
        scrollView.postsFrameChangedNotifications = true
        imageCache.registerEvictionObserver(owner: self) { [weak self] evictedId in
            guard let self else { return }
            for cell in self.cells.values where cell.shownImageId == evictedId {
                cell.clearImage()
            }
        }
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    func tearDown() {
        NotificationCenter.default.removeObserver(self)
        imageCache.unregisterEvictionObserver(owner: self)
        for cell in cells.values {
            cell.clearImage()
            cell.removeFromSuperview()
        }
        cells.removeAll()
        scrollView.removeFromSuperview()
    }

    func applyAppearance() {
        scrollView.backgroundColor = Theme.margin.ns
        for cell in cells.values { cell.applyAppearance() }
    }

    func refresh() {
        let next = pageEditorView(core: core)
        let resetImages = next.tabId != model.tabId || next.thumbGeneration != model.thumbGeneration
        model = next
        if resetImages {
            imageCache.clearSidebar()
            for cell in cells.values { cell.clearImage() }
        }
        layoutAndPopulate()
    }

    @objc private func viewportChanged() {
        layoutAndPopulate()
    }

    private func handleKey(_ key: String, shift: Bool) -> Bool {
        switch key {
        case "escape":
            onCloseGrid?()
            return true
        case "delete":
            _ = core.act(action: .thumbKey(key: "delete", shift: false))
            return true
        case "left":
            _ = core.act(action: .thumbKey(key: "up", shift: shift))
            return true
        case "right":
            _ = core.act(action: .thumbKey(key: "down", shift: shift))
            return true
        default:
            return false
        }
    }

    private func layoutAndPopulate() {
        let width = max(scrollView.bounds.width, 240)
        let innerW = max(width - Self.padding * 2, Self.cellWidth)
        let cols = max(Int(floor((innerW + Self.gap) / (Self.cellWidth + Self.gap))), 1)
        let total = Int(model.pageCount)
        let rows = total > 0 ? (total + cols - 1) / cols : 0
        let gridW = CGFloat(cols) * Self.cellWidth + CGFloat(max(cols - 1, 0)) * Self.gap
        let startX = max(floor((width - gridW) / 2), Self.padding)
        let totalH = max(
            Self.padding * 2 + CGFloat(rows) * Self.cellHeight + CGFloat(max(rows - 1, 0)) * Self.gap,
            scrollView.bounds.height
        )
        contentView.frame = NSRect(x: 0, y: 0, width: width, height: totalH)

        guard total > 0 else {
            for cell in cells.values { cell.removeFromSuperview() }
            cells.removeAll()
            return
        }

        let visible = scrollView.contentView.bounds
        let strideY = Self.cellHeight + Self.gap
        // S21: Fetch strictly visible rows (letting Rust schedule overscan ONLY within cache budget) and adapt
        // thumbnail edge to the visible working set so every visible card fits inside the 8 MiB budget without churn.
        let firstRow = max(Int(floor((visible.minY - Self.padding) / strideY)), 0)
        let lastRow = min(max(Int(ceil((visible.maxY - Self.padding) / strideY)) - 1, firstRow), max(rows - 1, 0))
        let firstIdx = UInt32(min(firstRow * cols, total - 1))
        let lastIdx = UInt32(min((lastRow + 1) * cols - 1, total - 1))
        let totalVisible = lastIdx - firstIdx + 1
        // Match Rust's `MIN_THUMBNAIL_EDGE = 16` so even 256+ card multi-monitor viewports fit inside the
        // 8 MiB double-charged cache without omitting or starving any visible page (Astra M5 R6 #1).
        let remainingBytes = max(8 * 1024 * 1024 - imageCache.revealBytes * 2, 512 * 1024)
        let budgetEdge = Int(floor(sqrt(Double(remainingBytes) / Double(8 * max(Int(totalVisible) + 2, 1)))))
        let effectiveEdge = UInt16(max(16, min(Int(Self.maxEdgePx), budgetEdge)))

        let wantedRange = firstIdx..<(firstIdx + totalVisible)
        for (idx, cell) in cells where !wantedRange.contains(idx) {
            cell.removeFromSuperview()
            cells.removeValue(forKey: idx)
        }

        // Schedule ONE single bounded batch across the viewport (never call `pageEditorThumbs` twice in one layout
        // pass, since each call replaces Rust's pending `wanted` queue — Astra M5 R7 #1). Up to 4,095 visible cards
        // (far beyond macOS's 10,000×10,000 pt window limit) fit inside 8 MiB at 16 px; any hypothetical excess
        // still receives interactive page cards without starving the render queue.
        let thumbFetchCount = min(totalVisible, 4095)
        let fetched = pageEditorThumbs(core: core, first: firstIdx, count: thumbFetchCount, maxEdge: effectiveEdge)
        let fetchedByIndex = Dictionary(uniqueKeysWithValues: fetched.map { ($0.index, $0) })
        let activeIdx = model.activePage
        for rawIdx in firstIdx..<(firstIdx + totalVisible) {
            let item = fetchedByIndex[rawIdx] ?? PageThumbRow(
                index: rawIdx,
                imageId: 0,
                label: "\(rawIdx + 1)",
                aspectRatio: 0.7727,
                selected: false,
                current: rawIdx == model.currentPage,
                active: rawIdx == activeIdx,
                isBlank: false,
                widthPx: 0,
                heightPx: 0,
                bgra: Data()
            )
            let idx = Int(item.index)
            let r = idx / cols
            let c = idx % cols
            let frame = NSRect(
                x: startX + CGFloat(c) * (Self.cellWidth + Self.gap),
                y: Self.padding + CGFloat(r) * strideY,
                width: Self.cellWidth,
                height: Self.cellHeight
            )
            let cell = cells[item.index] ?? {
                let made = PageGridCard(frame: frame)
                made.onClick = { [weak self] page, clicks, shift, cmd in
                    self?.cardClicked(page: page, clicks: clicks, shift: shift, cmd: cmd)
                }
                made.menuProvider = { [weak self] page in
                    self?.contextMenu(for: page)
                }
                contentView.addSubview(made)
                cells[item.index] = made
                return made
            }()
            cell.frame = frame
            cell.show(row: item, image: imageFor(row: item))
        }
    }

    private func cardClicked(page: UInt32, clicks: Int, shift: Bool, cmd: Bool) {
        _ = core.act(action: .thumbClick(page: page, shift: shift, cmd: cmd))
        if clicks >= 2 && !shift && !cmd {
            onCloseGrid?()
        }
    }

    private func contextMenu(for page: UInt32) -> NSMenu? {
        let entries = pageEditorContextMenu(core: core, page: page)
        guard !entries.isEmpty else { return nil }
        contextPage = page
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
        _ = core.act(action: .thumbContext(page: contextPage, id: id))
    }

    private func imageFor(row: PageThumbRow) -> CGImage? {
        imageCache.image(for: row) { [weak self] evictedId in
            guard let self else { return }
            for cell in self.cells.values where cell.shownImageId == evictedId {
                cell.clearImage()
            }
        }
    }
}

private final class GridContentView: FlippedView {
    var onKey: ((String, Bool) -> Bool)?
    override var acceptsFirstResponder: Bool { true }

    override func keyDown(with event: NSEvent) {
        let shift = event.modifierFlags.contains(.shift)
        let mapped: String? = switch event.keyCode {
        case 53: "escape"
        case 51, 117: "delete"
        case 123: "left"
        case 124: "right"
        default: nil
        }
        if let mapped, onKey?(mapped, shift) == true { return }
        super.keyDown(with: event)
    }
}

/// Lightweight grid card storing ONLY scalar metadata (NEVER retaining raw BGRA pixel arrays — Astra M5 S8).
@MainActor private final class PageGridCard: FlippedView {
    private let cardLayer = CALayer()
    private let thumbLayer = CALayer()
    private let badge = TextLine()
    private var pageIndex: UInt32 = 0
    private var label: String = ""
    private var aspectRatio: Float = 0.77
    private var isSelected: Bool = false
    private var isCurrent: Bool = false
    private var isBlank: Bool = false
    private(set) var shownImageId: UInt64 = 0
    var onClick: ((UInt32, Int, Bool, Bool) -> Void)?
    var menuProvider: ((UInt32) -> NSMenu?)?

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        cardLayer.cornerRadius = 8
        cardLayer.actions = ["bounds": NSNull(), "position": NSNull(), "backgroundColor": NSNull(), "borderColor": NSNull()]
        thumbLayer.cornerRadius = 4
        thumbLayer.masksToBounds = true
        thumbLayer.contentsGravity = .resizeAspect
        thumbLayer.actions = ["bounds": NSNull(), "position": NSNull(), "contents": NSNull()]
        layer?.addSublayer(cardLayer)
        layer?.addSublayer(thumbLayer)
        addSubview(badge)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func clearImage() {
        thumbLayer.contents = nil
        shownImageId = 0
    }

    func show(row: PageThumbRow, image: CGImage?) {
        pageIndex = row.index
        label = row.label
        aspectRatio = row.aspectRatio
        isSelected = row.selected
        isCurrent = row.current
        isBlank = row.isBlank
        // S21: Always clear stale images when a blank/reordered/uncached page occupies a reused card!
        if !row.isBlank, let image, row.imageId != 0 {
            thumbLayer.contents = image
            shownImageId = row.imageId
        } else {
            thumbLayer.contents = nil
            shownImageId = 0
        }
        applyAppearance()
        needsLayout = true
    }

    func applyAppearance() {
        cardLayer.backgroundColor = isSelected
            ? Theme.accent.ns.withAlphaComponent(Theme.dark ? 0.22 : 0.12).cgColor
            : Theme.panelCard.cg
        cardLayer.borderWidth = isSelected ? 2.0 : (isCurrent ? 1.25 : 0.5)
        cardLayer.borderColor = isSelected
            ? Theme.accent.cg
            : (isCurrent ? Theme.accent.ns.withAlphaComponent(0.6).cgColor : Theme.panelBorder.cg)
        thumbLayer.backgroundColor = isBlank ? NSColor.white.cgColor : Theme.segmentTrack.cg
        thumbLayer.borderWidth = 0.5
        thumbLayer.borderColor = Theme.hairline.cg
        badge.set(
            label,
            font: .monospacedDigitSystemFont(ofSize: 11.5, weight: isSelected || isCurrent ? .semibold : .regular),
            color: (isSelected || isCurrent ? Theme.accent : Theme.textQuiet).ns,
            alignment: .center
        )
    }

    override func layout() {
        super.layout()
        let w = bounds.width
        let h = bounds.height
        let labelH: CGFloat = 20
        let cardH = h - labelH - 4
        cardLayer.frame = NSRect(x: 0, y: 0, width: w, height: cardH)
        let inset: CGFloat = 10
        let maxW = max(w - inset * 2, 20)
        let maxH = max(cardH - inset * 2, 20)
        let ratio = CGFloat(aspectRatio)
        let tw: CGFloat
        let th: CGFloat
        if maxW / maxH > ratio {
            th = maxH
            tw = max(th * ratio, 24)
        } else {
            tw = maxW
            th = max(tw / max(ratio, 0.2), 24)
        }
        thumbLayer.frame = NSRect(x: floor((w - tw) / 2), y: floor((cardH - th) / 2), width: tw, height: th)
        badge.frame = NSRect(x: 4, y: cardH + 4, width: w - 8, height: labelH)
    }

    override func mouseDown(with event: NSEvent) {
        let shift = event.modifierFlags.contains(.shift)
        let cmd = event.modifierFlags.contains(.command)
        onClick?(pageIndex, event.clickCount, shift, cmd)
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        menuProvider?(pageIndex)
    }
}
