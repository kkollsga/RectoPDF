import AppKit
import QuartzCore

/// A row: only its name at rest. Its chevron and page number come with hover, and all it draws comes from Rust's row.
class SidebarCell: NSView {
    let name = TextLine()
    let pageNumber = TextLine()
    let chevron = TextLine()
    /// A contents row's fold, on the left of its name, with the pointer in the sidebar.
    let fold = TextLine()
    /// Small clickable unsaved-changes marker on a tab row (owner, 2026-12-28).
    let saveMarker = TabSaveMarkerButton(frame: .zero)
    let pill = CALayer()
    let railLine = CALayer()
    let railFill = CALayer()
    let railDot = CALayer()
    private var row: SidebarRow?
    private var folded = false
    private var hovered = false

    override var isFlipped: Bool { true }

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        for part in [pill, railLine, railFill, railDot] {
            part.actions = ["position": NSNull(), "bounds": NSNull(), "hidden": NSNull(), "backgroundColor": NSNull()]
            layer?.addSublayer(part)
        }
        pill.cornerRadius = 7
        railDot.cornerRadius = 3.5
        for label in [name, pageNumber, chevron, fold] { addSubview(label) }
        saveMarker.isHidden = true
        saveMarker.onSave = { [weak self] in
            guard let self, let tab = self.row?.tab, tab != 0 else { return }
            self.savePressed?(tab)
        }
        addSubview(saveMarker)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    /// What goes beside a name when something's wrong with its file. Rust's.
    var noticeMark = ""
    /// Tooltip & VoiceOver label for a tab row's clickable unsaved marker. Rust's.
    var tabSaveTooltip = ""
    /// The words for a contents row's fold action, Rust's, or nothing for a row with none.
    @MainActor static var foldActionName: ((SidebarRow) -> String?)?
    /// What the fold action does: what a click on the fold does.
    var foldPressed: (() -> Void)?
    /// What clicking a tab row's unsaved marker does: saves that specific tab via Rust.
    var savePressed: ((UInt32) -> Void)?

    func show(row: SidebarRow, foldedActive: Bool, hovered: Bool) {
        self.row = row
        self.folded = foldedActive
        self.hovered = hovered
        needsLayout = true
        applyLook()
        if row.kind == .contents { describeContents(row) }
    }

    /// A contents row to VoiceOver: its name, whether its sections show, and its fold as an action, since the fold itself shows only under the pointer.
    private func describeContents(_ row: SidebarRow) {
        setAccessibilityElement(true)
        setAccessibilityRole(.row)
        setAccessibilityLabel(row.text)
        let name = MainActor.assumeIsolated { Self.foldActionName?(row) }
        setAccessibilityExpanded(row.expandable && row.expanded)
        setAccessibilityCustomActions(name.map { name in
            [NSAccessibilityCustomAction(name: name) { [weak self] in
                self?.foldPressed?()
                return self?.foldPressed != nil
            }]
        } ?? [])
    }

    /// What it's showing, so QA can hold it to the model.
    var shownRow: SidebarRow? { row }

    func applyLook() {
        guard let row else { return }
        let isTab = row.kind == .tab
        // A tab side by side with others reads as the active one does, so the sidebar says which are being compared.
        let active = isTab && (row.current || row.inComparison)
        pill.isHidden = !active
        pill.backgroundColor = Theme.rowActive.cg
        let isNote = row.kind == .note
        let font: NSFont = isNote ? Self.noteFont : active ? .systemFont(ofSize: 14, weight: .semibold) : row.current ? .systemFont(ofSize: 13.5, weight: .semibold) : .systemFont(ofSize: isTab ? 14 : 13.5)
        let color = isNote ? (hovered && row.action != nil ? Theme.accent : Theme.textQuiet) : active ? Theme.textStrong : row.current ? Theme.accent : row.railFilled && !isTab ? Theme.textBody : Theme.textQuiet
        // A note's words are Rust's, and what it means comes on hover, as everything else in the sidebar does.
        name.set(row.notice == nil || isNote ? row.text : "\(noticeMark) \(row.text)", font: font, color: color.ns)
        toolTip = row.notice
        pageNumber.set(row.page.map(String.init) ?? "", font: .monospacedDigitSystemFont(ofSize: 11.5, weight: .regular), color: (row.current ? Theme.accent : Theme.textQuiet).ns, alignment: .right)
        pageNumber.isHidden = isTab || !hovered || row.page == nil
        chevron.set(folded ? "›" : "⌄", font: .systemFont(ofSize: 14, weight: .medium), color: Theme.textQuiet.ns, alignment: .center)
        chevron.isHidden = !(active && hovered)
        let showSave = isTab && row.edited
        saveMarker.isHidden = !showSave
        if showSave { saveMarker.configure(tooltip: tabSaveTooltip) }
        // Owner, 2026-11-07: "there should be a collapse toggle button for sections with sub chapters on the left side of the headers". Calm at rest, as every detail in the sidebar is: it comes with the pointer.
        fold.set(row.expanded ? "⌄" : "›", font: .systemFont(ofSize: 12, weight: .medium), color: Theme.textQuiet.ns, alignment: .center)
        fold.isHidden = !(row.kind == .contents && row.expandable && hovered)
        let isContents = row.kind == .contents
        railLine.isHidden = !isContents
        railFill.isHidden = !(isContents && row.railFilled)
        railDot.isHidden = !(isContents && row.current)
        railLine.backgroundColor = Theme.railRest.cg
        railFill.backgroundColor = Theme.accent.cg
        railDot.backgroundColor = Theme.accent.cg
    }

    /// Where a contents row's fold goes: just left of its name, clear of the rail.
    func foldPlace(indent: CGFloat, height: CGFloat, markHeight: CGFloat) -> NSRect {
        NSRect(x: indent - 15, y: floor((height - markHeight) / 2), width: 13, height: markHeight)
    }

    /// Whether a point in this cell is on its fold, with a little room around it, so it's easy to hit.
    func isOnFold(_ point: NSPoint) -> Bool {
        guard let row, row.kind == .contents, row.expandable else { return false }
        let indent = 40 + CGFloat(min(Int(row.depth), 5)) * 14
        return point.x >= indent - 19 && point.x < indent - 1
    }

    /// Whether a point in this cell is over its clickable unsaved-changes save marker (suppresses truncated-name reveal — Astra S4).
    func isOnSaveMarker(_ point: NSPoint) -> Bool {
        !saveMarker.isHidden && saveMarker.frame.contains(point)
    }

    /// The colour its name is drawn in now, which the full name on hover takes too.
    var nameColor: NSColor {
        guard let row else { return Theme.textStrong.ns }
        let isTab = row.kind == .tab
        if row.kind == .note { return (hovered && row.action != nil ? Theme.accent : Theme.textQuiet).ns }
        if isTab && row.current { return Theme.textStrong.ns }
        return (row.current ? Theme.accent : row.railFilled && !isTab ? Theme.textBody : Theme.textQuiet).ns
    }

    /// Its name doesn't fit where it's drawn.
    var isCutOff: Bool {
        name.size().width > name.frame.width + 0.5
    }

    /// The name's place, in the view given.
    func namePlace(in view: NSView) -> NSRect {
        name.convert(name.bounds, to: view)
    }

    /// A note over the contents: smaller and quieter than any entry.
    static let noteFont = NSFont.systemFont(ofSize: 12, weight: .regular)

    var nameFont: NSFont { row?.kind == .note ? Self.noteFont : row?.kind == .tab && row?.current == true ? .systemFont(ofSize: 14, weight: .semibold) : row?.current == true ? .systemFont(ofSize: 13.5, weight: .semibold) : .systemFont(ofSize: row?.kind == .tab ? 14 : 13.5) }

    override func layout() {
        super.layout()
        guard let row else { return }
        let (width, height) = (bounds.width, bounds.height)
        let isTab = row.kind == .tab
        pill.frame = NSRect(x: 8, y: 0, width: width - 16, height: height)
        let railX: CGFloat = 25
        // The filled part stops at the dot, on the row being read.
        railLine.frame = NSRect(x: railX - 0.75, y: row.railFirst ? 4 : 0, width: 1.5, height: height - (row.railFirst ? 4 : 0) - (row.railLast ? 4 : 0))
        railFill.frame = NSRect(x: railX - 0.75, y: row.railFirst ? 4 : 0, width: 1.5, height: row.current ? height / 2 - (row.railFirst ? 4 : 0) : height - (row.railFirst ? 4 : 0))
        railDot.frame = NSRect(x: railX - 3.5, y: height / 2 - 3.5, width: 7, height: 7)
        let indent = isTab ? 18 : 40 + CGFloat(min(Int(row.depth), 5)) * 14
        let hasSave = !saveMarker.isHidden
        let showChevron = !chevron.isHidden
        // Names get the whole row at rest. Unsaved marker, page numbers and the chevron make room when they show.
        let right: CGFloat = if isTab {
            if hasSave && showChevron { width - 62 }
            else if hasSave || showChevron { width - 40 }
            else { width - 18 }
        } else {
            width - (hovered ? 44 : 14)
        }
        let text = name.size()
        name.frame = NSRect(x: indent, y: floor((height - text.height) / 2), width: max(min(text.width, right - indent), 20), height: text.height)
        let digits = pageNumber.size()
        pageNumber.frame = NSRect(x: width - 58, y: floor((height - digits.height) / 2), width: 40, height: digits.height)
        let mark = chevron.size()
        let chevronX: CGFloat = hasSave && showChevron ? width - 36 : width - 42
        let chevronW: CGFloat = hasSave && showChevron ? 20 : 24
        chevron.frame = NSRect(x: chevronX, y: floor((height - mark.height) / 2), width: chevronW, height: mark.height)
        let saveX: CGFloat = showChevron ? width - 58 : width - 36
        saveMarker.frame = NSRect(x: saveX, y: floor((height - 22) / 2), width: 22, height: 22)
        let foldMark = fold.size()
        fold.frame = foldPlace(indent: indent, height: height, markHeight: foldMark.height)
    }
}

/// The contents' scrolling area. A wheel or a scroller moving it is the reader looking somewhere.
final class ContentsScrollView: NSScrollView {
    var userScrolled: (() -> Void)?
    var pointerMoved: ((Bool) -> Void)?
    private var pointerArea: NSTrackingArea?

    override func scrollWheel(with event: NSEvent) {
        super.scrollWheel(with: event)
        userScrolled?()
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if pointerArea == nil {
            let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInActiveApp, .inVisibleRect], owner: self, userInfo: nil)
            addTrackingArea(area)
            pointerArea = area
        }
    }

    override func mouseEntered(with event: NSEvent) { pointerMoved?(true) }
    override func mouseExited(with event: NSEvent) { pointerMoved?(false) }
}

/// Runs a closure on each frame while something's moving, and nothing at all otherwise. On a screen it's the display's own beat, and off one, where a display link doesn't fire, a timer.
@MainActor final class FrameRunner: NSObject {
    private weak var view: NSView?
    private let onScreen: Bool
    private let tick: (Double) -> Bool
    private var link: CADisplayLink?
    private var timer: Timer?
    private var last = 0.0

    /// `tick` is given the seconds since the last frame, and says whether to go on.
    init(view: NSView, onScreen: Bool, tick: @escaping (Double) -> Bool) {
        self.view = view
        self.onScreen = onScreen
        self.tick = tick
    }

    var isRunning: Bool { link != nil || timer != nil }

    func start() {
        guard !isRunning else { return }
        last = CACurrentMediaTime()
        if onScreen, let made = view?.displayLink(target: self, selector: #selector(fire)) {
            made.add(to: .main, forMode: .common)
            link = made
        } else {
            let made = Timer(timeInterval: 1.0 / 60.0, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated { self?.fire() }
            }
            RunLoop.main.add(made, forMode: .common)
            timer = made
        }
    }

    func stop() {
        link?.invalidate()
        timer?.invalidate()
        link = nil
        timer = nil
    }

    @objc private func fire() {
        let now = CACurrentMediaTime()
        let dt = now - last
        last = now
        if !tick(dt) { stop() }
    }
}

/// The note over a tab's contents. A click on it does what Rust's row says, and the pointer resting on it shows what it means.
final class NoteCell: SidebarCell {
    var clicked: (() -> Void)?

    override func mouseDown(with event: NSEvent) {
        clicked?()
    }
}

/// The active tab's row: its name, the note over its contents if Rust has one, and the contents under them in a scrolling area of their own. The note stays put while the contents scroll, so a generated list is labelled wherever it's scrolled to.
final class ActiveTabCell: FlippedView {
    let tab = SidebarCell(frame: .zero)
    let note = NoteCell(frame: .zero)
    private weak var modeBar: NSView?
    private var modeBarHeight: CGFloat = 0
    private weak var box: NSView?
    private var noteHeight: CGFloat = 0

    override init(frame: NSRect) {
        super.init(frame: frame)
        addSubview(tab)
        addSubview(note)
        note.isHidden = true
    }

    /// Shows the note, or hides it with no height.
    func showNote(_ row: SidebarRow?, height: CGFloat, hovered: Bool) {
        noteHeight = row == nil ? 0 : height
        note.isHidden = row == nil
        if let row { note.show(row: row, foldedActive: false, hovered: hovered) }
        needsLayout = true
    }

    func holdModeSwitch(_ bar: NSView?, height: CGFloat) {
        if let bar, bar.superview !== self {
            bar.removeFromSuperview()
            addSubview(bar)
        }
        if bar == nil, let modeBar, modeBar.superview === self { modeBar.removeFromSuperview() }
        modeBar = bar
        modeBarHeight = bar == nil ? 0 : height
        needsLayout = true
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func hold(_ contents: NSView?, tabHeight: CGFloat) {
        if let contents, contents.superview !== self {
            contents.removeFromSuperview()
            addSubview(contents)
        }
        if contents == nil, let box, box.superview === self { box.removeFromSuperview() }
        box = contents
        self.tabHeight = tabHeight
        needsLayout = true
    }

    private var tabHeight: CGFloat = 32

    override func layout() {
        super.layout()
        tab.frame = NSRect(x: 0, y: 0, width: bounds.width, height: tabHeight)
        modeBar?.frame = NSRect(x: 0, y: tabHeight, width: bounds.width, height: modeBarHeight)
        let top = tabHeight + modeBarHeight
        note.frame = NSRect(x: 0, y: top, width: bounds.width, height: noteHeight)
        box?.frame = NSRect(x: 0, y: top + noteHeight, width: bounds.width, height: max(bounds.height - top - noteHeight, 0))
    }
}

/// The tabs, with the active tab's contents under it in a scrolling area of their own, whose height Rust decides. Both are tables with reused rows, and contents rows are fetched for what's on screen, so a thousand tabs or a 10,000-entry outline cost what fills the sidebar.
/// The tabs' table. A control-click on a Mac is a right-click unless something takes it, and AppKit can turn it into one before the table's action: here it's the owner's way to compare (2026-11-08: "Ctrl clicking more then one pdf should enable comparison view"), so it's taken first and said by row.
final class TabTable: NSTableView {
    var controlClicked: ((Int) -> Void)?
    /// ← or →, with nothing held, with this list holding the keyboard: says whether it was taken.
    var arrowPressed: ((String) -> Bool)?

    override func keyDown(with event: NSEvent) {
        let key: String? = switch event.specialKey {
        case .leftArrow?: "left"
        case .rightArrow?: "right"
        default: nil
        }
        if let key, event.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty, arrowPressed?(key) == true { return }
        super.keyDown(with: event)
    }

    override func mouseDown(with event: NSEvent) {
        if event.modifierFlags.contains(.control), let controlClicked {
            controlClicked(row(at: convert(event.locationInWindow, from: nil)))
            return
        }
        super.mouseDown(with: event)
    }

    override func rightMouseDown(with event: NSEvent) {
        // A control-click that reached here as a right-click, with no menu of the table's own to show.
        if event.modifierFlags.contains(.control), let controlClicked {
            controlClicked(row(at: convert(event.locationInWindow, from: nil)))
            return
        }
        super.rightMouseDown(with: event)
    }
}

/// The contents' table, whose right-click menu is made by the sidebar (Rust's words), for the row under the pointer.
final class ContentsTable: NSTableView {
    var menuForRow: ((Int) -> NSMenu?)?

    override func menu(for event: NSEvent) -> NSMenu? {
        menuForRow?(row(at: convert(event.locationInWindow, from: nil)))
    }
}

@MainActor final class SidebarPane: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    let view = FlippedView()
    let scroll = NSScrollView()
    let table = TabTable()
    let contentsScroll = ContentsScrollView()
    let contentsTable = ContentsTable()
    let contentsThumb = ThumbView()
    let tabsThumb = ThumbView()
    let addButton = NSButton(title: "", target: nil, action: nil)
    let moreButton = NSButton(title: "", target: nil, action: nil)
    /// ⌘K's palette, over the tabs and contents while it's open.
    let palette: PalettePane
    /// Find, over the tabs while it's open.
    let find: FindPane
    /// Contents | Pages pill switch and virtualized page thumbnails strip (Edit Mode M2).
    let modeSwitch = SidebarModeSwitch(frame: .zero)
    let thumbnails: PageThumbnailsPane
    private(set) var panel: PanelView?
    private var panelModel = PanelModel(open: false, buttonTooltip: "", compactWidth: 236, sections: [])
    private var panelHeight: CGFloat = 0
    private var lastTextFormat: TextFormatModel?
    var performAction: ((String) -> Void)?
    var onTextFormatAction: ((String, String, UInt32) -> Void)?
    var canPerformAction: ((String) -> Bool)?
    var beforePaste: (() -> Void)?
    private let core: AppCore
    private let noticeMark: String
    private let tabSaveTooltip: String
    private(set) var model = SidebarView(tabsVersion: 0, tabCount: 0, activeIndex: nil, contentsCount: 0, contentsVersion: 0, contentsChangedFrom: 0, contentsRemoved: 0, contentsInserted: 0, contentsPlaceShift: 0, contentsCurrent: nil, tocOpen: false, edited: false, undoneOwnerSteps: false, contentsNote: nil)
    /// The tabs, pulled only when their version moves.
    private(set) var tabs: [SidebarRow] = []
    private var shownTabsVersion: UInt64 = 0
    private var shownContentsVersion: UInt64 = 0
    private var activeIndex: Int?
    private var layout = SidebarLayout(tabRow: 32, contentsRow: 28, contentsHeight: 0, tabsScroll: false, noteHeight: 0, modeBarHeight: 0, showingPages: false, tocShown: false, findBlock: 0, findList: 0, findRow: 24, findField: 28, findStatus: 20)
    private(set) var hoveredRow: Int?
    /// The contents row a right-click menu was last made for, which its item acts on.
    private var menuRow: SidebarRow?
    var addPressed: (() -> Void)?
    private var tracking: NSTrackingArea?
    private var frames: FrameRunner?
    /// As the system says, or what QA set.
    var reduceMotion: Bool?
    private var pointerInContents = false
    /// Where a shortened name goes. One label for the whole list, and no tracking area per row: the row comes from where the pointer is.
    weak var revealHost: NSView?
    private let reveal = RevealLabel()
    private var revealTimer: Timer?
    private var revealedRow: Int?
    private(set) var lastPointerRow: Int?
    private let revealDelay: TimeInterval
    /// How far rows opening and closing have moved the scroll, so what QA records is what the eye sees.
    private var rowShift = 0.0
    /// When the contents' fade over rows going in ends, and when rows sliding in and out do. Times, not timers: nothing runs to keep them.
    private var fadeUntil: CFTimeInterval = 0
    private var rowsUntil: CFTimeInterval = 0

    init(core: AppCore, strings: AppStrings, isQuiet: Bool) {
        self.core = core
        noticeMark = strings.noticeMark
        tabSaveTooltip = strings.tabSaveTooltip
        revealDelay = core.limits().revealDelaySeconds
        palette = PalettePane(core: core)
        find = FindPane(core: core)
        thumbnails = PageThumbnailsPane(core: core)
        super.init()
        modeSwitch.onSelect = { [weak self] pages in
            MainActor.assumeIsolated {
                guard let self else { return }
                _ = self.core.act(action: .sidebarTab(pages: pages))
            }
        }
        thumbnails.performAction = { [weak self] id in self?.performAction?(id) }
        thumbnails.canPerformAction = { [weak self] id in self?.canPerformAction?(id) ?? false }
        thumbnails.beforePaste = { [weak self] in self?.beforePaste?() }
        palette.beforeRun = { [weak self] id in if id == "edit.paste" { self?.beforePaste?() } }
        frames = FrameRunner(view: contentsScroll, onScreen: !isQuiet) { [weak self] dt in
            MainActor.assumeIsolated { self?.frame(dt) ?? false }
        }
        view.wantsLayer = true
        ThumbView.configure(core)
        SidebarCell.foldActionName = { core.foldActionName(row: $0) }
        contentsThumb.list = "contents"
        tabsThumb.list = "tabs"
        table.arrowPressed = { [weak self] key in MainActor.assumeIsolated { self?.foldKey(key) ?? false } }
        for (scrollView, list) in [(scroll, table), (contentsScroll as NSScrollView, contentsTable)] {
            scrollView.documentView = list
            scrollView.automaticallyAdjustsContentInsets = false
            // The thumb is a view of its own (`ThumbView`), so the system's scroller, and its track, never show.
            scrollView.hasVerticalScroller = false
            scrollView.hasHorizontalScroller = false
            scrollView.drawsBackground = false
            scrollView.contentView.drawsBackground = false
            list.addTableColumn(NSTableColumn(identifier: .init("row")))
            list.headerView = nil
            list.backgroundColor = .clear
            list.style = .plain
            list.intercellSpacing = .zero
            list.selectionHighlightStyle = .none
            list.gridStyleMask = []
            list.allowsEmptySelection = true
            list.dataSource = self
            list.delegate = self
            list.target = self
        }
        // Clicks still come as actions. Neither takes the focus, so ⌘A and ⌘C go on reaching the page after a click on a row: a table with the focus answers Select All itself, and greys it out.
        table.refusesFirstResponder = true
        contentsTable.refusesFirstResponder = true
        contentsTable.menuForRow = { [weak self] row in self?.contentsMenu(row: row) }
        table.action = #selector(tabClicked)
        table.controlClicked = { [weak self] row in MainActor.assumeIsolated { self?.compareTab(row) } }
        table.registerForDraggedTypes([PageThumbTable.internalDragType])
        contentsTable.action = #selector(contentsClicked)
        // One height for every row, so the table asks nothing per row, however many there are.
        contentsTable.rowHeight = 28
        updateContentsScroller()
        contentsScroll.userScrolled = { [weak self] in self?.noteUserScrolled() }
        contentsThumb.attach(to: contentsScroll)
        contentsThumb.userScrolled = { [weak self] in self?.noteUserScrolled() }
        tabsThumb.attach(to: scroll)
        contentsScroll.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(self, selector: #selector(contentsMoved), name: NSView.boundsDidChangeNotification, object: contentsScroll.contentView)
        contentsScroll.pointerMoved = { [weak self] inside in self?.setContentsPointer(inside) }
        NotificationCenter.default.addObserver(self, selector: #selector(contentsLiveScrolled), name: NSScrollView.didLiveScrollNotification, object: contentsScroll)
        view.addSubview(find.view)
        view.addSubview(scroll)
        view.addSubview(addButton)
        addButton.isBordered = false
        addButton.title = ""
        addButton.toolTip = strings.addTooltip
        addButton.image = NSImage(systemSymbolName: "plus", accessibilityDescription: strings.addTooltip)
        addButton.imagePosition = .imageOnly
        addButton.target = self
        addButton.action = #selector(addClicked)
        view.addSubview(moreButton)
        moreButton.isBordered = false
        moreButton.wantsLayer = true
        moreButton.layer?.cornerRadius = 6
        moreButton.image = NSImage(systemSymbolName: "ellipsis", accessibilityDescription: core.panel().buttonTooltip)
        moreButton.imagePosition = .imageOnly
        moreButton.toolTip = core.panel().buttonTooltip
        moreButton.target = self
        moreButton.action = #selector(moreClicked)
        view.addSubview(palette.view)
        NotificationCenter.default.addObserver(self, selector: #selector(frameChanged), name: NSView.frameDidChangeNotification, object: view)
        view.postsFrameChangedNotifications = true
    }

    /// Where they are is kept, however they got there.
    @objc private func contentsMoved() {
        core.contentsPosition(y: contentsY)
    }

    @objc private func contentsLiveScrolled() {
        noteUserScrolled()
    }

    private func noteUserScrolled() {
        frames?.stop()
        core.contentsUserScrolled()
    }

    /// What the reader's own scroll does, for `recto qa contents-scroll`.
    func userScrollContents(toRow row: Int) {
        noteUserScrolled()
        contentsTable.scrollRowToVisible(min(row, Int(model.contentsCount) - 1))
    }

    /// What the pointer entering or leaving the contents does, and what `recto qa contents-pointer` calls.
    func setContentsPointer(_ inside: Bool) {
        pointerInContents = inside
        updateContentsScroller()
        core.contentsPointer(inside: inside)
        if inside { frames?.stop() }
    }

    /// A move of the contents isn't the reader's, so thin scrollers that come with movement stay off it, and with the pointer over them they're the system's as usual. A Mac set to always show them gets that.
    func updateContentsScroller() {
        contentsScroll.hasVerticalScroller = false
        contentsThumb.refresh()
        tabsThumb.refresh()
    }

    private var contentsY: Double { contentsScroll.contentView.bounds.minY }

    private func setContentsY(_ y: Double) {
        let clip = contentsScroll.contentView
        var origin = clip.bounds.origin
        origin.y = y
        clip.setBoundsOrigin(clip.constrainBoundsRect(NSRect(origin: origin, size: clip.bounds.size)).origin)
        contentsScroll.reflectScrolledClipView(clip)
    }

    /// One frame of a move. Rust says where to be, and when to stop. Nothing runs once it has.
    private func frame(_ dt: Double) -> Bool {
        guard let next = core.contentsStep(position: contentsY, dt: dt) else { return false }
        setContentsY(next)
        return true
    }

    private var shouldReduceMotion: Bool {
        reduceMotion ?? NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }

    /// Where the contents were on this step, what the eye sees: moving the scroll to match rows opening above isn't movement.
    func contentsSample() -> (y: Double, currentVisible: Bool) {
        let visible = contentsTable.rows(in: contentsTable.visibleRect)
        return (contentsY - rowShift, model.contentsCurrent.map { visible.contains(Int($0)) } ?? true)
    }

    /// The reader's place and the contents' own position, for QA.
    func contentsReport() -> [String: Any] {
        let visible = contentsTable.rows(in: contentsTable.visibleRect)
        let shown = tocShown && contentsScroll.superview != nil
        // Not in their row at all, as well as in it with no height: CI run 43751284816 had the contents out of the view tree (`row_views` 18 then 0, the table's
        // 28 rows unchanged), and the line this says was asked only for the second, so the apps said nothing.
        if tocShown, contentsHeight > 0, activeIndex != nil, !shown || contentsScroll.frame.height == 0 { sayContentsWithoutHeight() }
        return [
            "count": Int(model.contentsCount),
            "current": model.contentsCurrent.map { Int($0) as Any } ?? NSNull(),
            "height": shown ? contentsScroll.frame.height : 0,
            "first_visible": shown ? visible.location : 0,
            "visible_rows": shown ? visible.length : 0,
            "current_in_view": shown && (model.contentsCurrent.map { visible.contains(Int($0)) } ?? false),
            "following": tocShown && core.contentsIsFollowing(),
            "moving": tocShown && core.contentsIsMoving(),
            "frames_running": tocShown && (frames?.isRunning ?? false),
            "scroll_y": shown ? contentsY : 0,
            "reduce_motion": shouldReduceMotion,
            "row_views": shown ? contentsTable.subviews.count : 0,
            "table_rows": contentsTable.numberOfRows,
            "stale_rows": staleContentsRows(),
            "scroller": contentsScroll.hasVerticalScroller,
            "thumb": contentsThumb.report,
            "tabs_thumb": tabsThumb.report,
            "accessibility": contentsAccessibility(),
            "tab_rows_on_screen": table.rows(in: table.visibleRect).length,
            "tabs_scroll": layout.tabsScroll,
            "list_height": scroll.frame.height,
            "panel_button_on_screen": moreButton.frame.maxY <= view.bounds.height && !moreButton.isHidden,
            "note": tocShown ? (model.contentsNote?.text ?? "") : "",
            "note_height": noteHeight,
        ]
    }

    private var saidContentsWithoutHeight = false

    /// The last time the active row was asked to hold the contents: for which row, with what room, and whether it took them or let them go.
    private var lastHold: (row: Int, room: CGFloat, held: Bool)?

    /// The contents with no height in their row, or not in it at all, where the room says they have some, once in the run's messages with what the row and the
    /// view holding them were: seen on CI only (`contents.accessibility.len: 12 then 0` after a restart, runs 43079093694 and 43751284816), and not here with
    /// the state read late, the window made again, jitter or load, so the next time says which it was: let go of by a hold with no room (`last held`), or
    /// lost with a row view the table no longer has (`the active row's view`).
    private func sayContentsWithoutHeight() {
        guard !saidContentsWithoutHeight else { return }
        saidContentsWithoutHeight = true
        let holder = contentsScroll.superview
        let row = activeIndex.map { table.rect(ofRow: $0).height } ?? -1
        let rowView = activeIndex.flatMap { table.view(atColumn: 0, row: $0, makeIfNecessary: false) }
        let isTheRows = rowView != nil && rowView === holder
        let held = lastHold.map { "for row \($0.row) with room \($0.room), \($0.held ? "taken" : "let go")" } ?? "never"
        let ownView = rowView.map { "\(type(of: $0)), in the window \($0.window != nil)" } ?? "none"
        FileHandle.standardError.write(Data("recto: the contents had no height in a report: room \(layout.contentsHeight), active row \(activeIndex ?? -1) of height \(row), the view holding them \(holder.map { "\($0.bounds.height) high, needing layout \($0.needsLayout), in the window \($0.window != nil), the row's own view \(isTheRows)" } ?? "none"), the active row's view \(ownView), last held \(held), the tabs' table \(table.visibleRect.height) high in view, in the window \(table.window != nil).\n".utf8))
    }

    /// Row views the table holds that show something other than the model says. There should never be any.
    private func staleContentsRows() -> Int {
        var stale = 0
        contentsTable.enumerateAvailableRowViews { [self] _, row in
            guard let shown = (contentsTable.view(atColumn: 0, row: row, makeIfNecessary: false) as? SidebarCell)?.shownRow else { return }
            if core.contentsRows(first: UInt32(row), count: 1).first != shown { stale += 1 }
        }
        return stale
    }

    /// **What's moving in the sidebar**, by name, and nothing at rest: the contents' fade over rows going in, rows sliding in and out (a row view the table is still taking away counts), the contents drifting to the place being read, and a shortened name about to be shown in full. `qa wait-settled` waits until there's none, so a shot never catches two rows drawn over each other.
    func runningAnimations() -> [String] {
        let now = CACurrentMediaTime()
        var running: [String] = []
        if now < fadeUntil { running.append("contents_fade") }
        if now < rowsUntil || contentsTable.subviews.contains(where: { $0 is NSTableRowView && !$0.isHidden && contentsTable.row(for: $0) < 0 }) { running.append("contents_rows") }
        if frames?.isRunning == true { running.append("contents_drift") }
        if revealTimer != nil { running.append("name_reveal") }
        // A query still finding: its list and line aren't what they'll be.
        if find.model.open && core.findView().running { running.append("find_searching") }
        return running
    }

    /// Tabs and contents, as a person counts them.
    var rowCount: Int { tabs.count + Int(tocShown ? model.contentsCount : 0) }

    private var showingPages: Bool { layout.showingPages }
    private var tocShown: Bool { layout.tocShown }
    private var modeBarHeight: CGFloat { layout.modeBarHeight }
    private var contentsHeight: CGFloat { layout.contentsHeight }
    private var noteHeight: CGFloat { layout.noteHeight }

    /// What a click on the note over the contents does, and what `recto qa click-row note` calls.
    func clickNote() {
        guard let note = model.contentsNote, model.tocOpen else { return }
        _ = core.act(action: .row(row: note, adding: false))
    }

    /// Bottom bar space reserved for `⋯`; collapses to 0 while the tools card is open so the card slides flush to the bottom (owner, 2026-12-28).
    private var bottomBarHeight: CGFloat { panelModel.open ? 0 : 40 }

    /// The room between the header and the bottom bar, which Find, the tabs and the contents share by Rust's rule.
    private var room: CGFloat { max(view.bounds.height - 52 - bottomBarHeight - panelHeight, 0) }

    /// Find's block at the top of that room, and the tabs under it.
    private func placeLists() {
        let width = view.bounds.width
        find.view.frame = NSRect(x: 0, y: 52, width: width, height: layout.findBlock)
        find.placeViews()
        scroll.frame = NSRect(x: 0, y: 52 + layout.findBlock, width: width, height: max(room - layout.findBlock, 0))
    }

    @objc private func frameChanged() {
        let size = view.bounds.size
        placeLists()
        palette.view.frame = NSRect(x: 0, y: 52, width: size.width, height: max(size.height - 52 - bottomBarHeight - panelHeight, 0))
        palette.placeViews()
        addButton.frame = NSRect(x: size.width - 38, y: 12, width: 22, height: 22)
        moreButton.frame = NSRect(x: size.width - 44, y: size.height - 36, width: 30, height: 26)
        panel?.frame = NSRect(x: 0, y: size.height - bottomBarHeight - panelHeight, width: size.width, height: panelHeight)
        if let column = table.tableColumns.first { column.width = size.width }
        if let column = contentsTable.tableColumns.first { column.width = size.width }
        thumbnails.resize(width: size.width)
        updateTracking()
        relayout()
    }

    /// Asks Rust how the room divides, and redraws only if that changed.
    private func relayout() {
        let next = core.sidebarLayout(room: room)
        guard next != layout else { return }
        let heightChanged = next.contentsHeight != layout.contentsHeight
        layout = next
        find.update(core.findView(), layout: next)
        placeLists()
        table.reloadData()
        find.takeFocusIfWanted()
        if heightChanged {
            core.contentsViewChanged()
            revealPlace()
        }
    }

    private func updateTracking() {
        if let tracking { view.removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .mouseMoved, .activeInActiveApp, .inVisibleRect], owner: self, userInfo: nil)
        view.addTrackingArea(area)
        tracking = area
    }

    // AppKit calls these by name on a tracking area's owner. This class isn't a responder, so nothing makes them Objective-C but saying so, by the name AppKit uses: a plain `@objc` here would be `mouseEnteredWith:`, which nothing calls.
    @objc(mouseEntered:) func mouseEntered(with event: NSEvent) { setHover(0) }

    @objc(mouseExited:) func mouseExited(with event: NSEvent) {
        setHover(nil)
        pointerAt(nil)
    }

    @objc(mouseMoved:) func mouseMoved(with event: NSEvent) {
        pointerAt(sidebarRow(atWindowPoint: event.locationInWindow))
    }

    /// The row under a point, counted down the sidebar as a person sees them. Worked out on demand, from the two tables, for any number of rows.
    private func sidebarRow(atWindowPoint point: NSPoint) -> Int? {
        if contentsScroll.superview != nil, contentsScroll.bounds.contains(contentsScroll.convert(point, from: nil)), let active = activeIndex {
            let row = contentsTable.row(at: contentsTable.convert(point, from: nil))
            return row >= 0 ? active + 1 + row : nil
        }
        let row = table.row(at: table.convert(point, from: nil))
        guard row >= 0 else { return nil }
        if let view = table.view(atColumn: 0, row: row, makeIfNecessary: false) {
            let cell = (view as? ActiveTabCell)?.tab ?? view as? SidebarCell
            if let cell, cell.isOnSaveMarker(cell.convert(point, from: nil)) {
                return nil
            }
        }
        if let active = activeIndex, row > active, tocShown { return row + Int(model.contentsCount) }
        return row
    }

    /// The pointer has reached a row, or left. After a short rest, a shortened name opens. A one-off timer, only while the pointer is on a row.
    private func pointerAt(_ row: Int?) {
        guard row != lastPointerRow else { return }
        lastPointerRow = row
        revealTimer?.invalidate()
        revealTimer = nil
        revealRow(nil)
        guard let row else { return }
        // At once, when Rust says there's no wait (owner, 2026-11-07: "The hover delay before showing the full toc name makes in not intuitive").
        if revealDelay <= 0 {
            revealRow(row)
            return
        }
        let timer = Timer(timeInterval: revealDelay, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.revealTimer = nil
                self?.revealRow(row)
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        revealTimer = timer
    }

    /// Where the pointer would be to rest on a shortened contents entry, for QA, and which row that is as the sidebar counts them.
    func cutOffContentsPlaceInWindow() -> (point: NSPoint, row: Int)? {
        guard let active = activeIndex, contentsScroll.superview != nil else { return nil }
        let visible = contentsTable.rows(in: contentsTable.visibleRect)
        for row in visible.location..<(visible.location + visible.length) {
            guard let cell = contentsTable.view(atColumn: 0, row: row, makeIfNecessary: false) as? SidebarCell, cell.isCutOff else { continue }
            return (cell.convert(NSPoint(x: cell.bounds.midX, y: cell.bounds.midY), to: nil), active + 1 + row)
        }
        return nil
    }

    /// What's drawn for a row, and its data, if it's on screen.
    private func cellAndRow(_ row: Int) -> (SidebarCell, SidebarRow)? {
        if tocShown, let active = activeIndex, row > active, row - active - 1 < Int(model.contentsCount) {
            let inContents = row - active - 1
            guard let cell = contentsTable.view(atColumn: 0, row: inContents, makeIfNecessary: false) as? SidebarCell, let data = core.contentsRows(first: UInt32(inContents), count: 1).first else { return nil }
            return (cell, data)
        }
        let tab = tocShown && activeIndex.map({ row > $0 }) == true ? row - Int(model.contentsCount) : row
        guard tab >= 0, tab < tabs.count, let view = table.view(atColumn: 0, row: tab, makeIfNecessary: false) else { return nil }
        guard let cell = (view as? ActiveTabCell)?.tab ?? view as? SidebarCell else { return nil }
        return (cell, tabs[tab])
    }

    /// What the pointer resting on a row does, and what `recto qa reveal` calls. Only a row that's cut off shows anything, and the words are Rust's.
    func revealRow(_ row: Int?) {
        revealedRow = row
        guard let row, let host = revealHost, let (cell, data) = cellAndRow(row), cell.isCutOff, !view.isHidden else {
            reveal.isHidden = true
            return
        }
        if reveal.superview !== host { host.addSubview(reveal) }
        // Above everything else in the window.
        reveal.removeFromSuperview()
        host.addSubview(reveal)
        reveal.show(core.rowReveal(row: data).text, font: cell.nameFont, color: cell.nameColor, over: cell.namePlace(in: host), room: host.bounds.width - 12)
    }

    func revealReport() -> [String: Any] {
        guard let row = revealedRow, let (cell, data) = cellAndRow(row) else { return ["row": revealedRow.map { $0 as Any } ?? NSNull(), "shown": false] }
        let full = core.rowReveal(row: data)
        return ["row": row, "cut_off": cell.isCutOff, "shown": !reveal.isHidden, "is_file_name": full.isFileName, "untrusted": ["text": full.text], "frame_right": reveal.frame.maxX, "sidebar_width": view.bounds.width]
    }

    /// What the pointer entering or leaving the sidebar does, and what `recto qa hover` calls.
    func setHover(_ row: Int?) {
        guard row != hoveredRow else { return }
        hoveredRow = row
        // Page numbers and the chevron come with hovering the list, as in the concept.
        reloadCells()
    }

    private func reloadCells() {
        table.enumerateAvailableRowViews { [self] _, index in
            guard index < tabs.count, let view = table.view(atColumn: 0, row: index, makeIfNecessary: false) else { return }
            let cell = (view as? ActiveTabCell)?.tab ?? view as? SidebarCell
            cell?.show(row: tabs[index], foldedActive: !model.tocOpen && !showingPages, hovered: hoveredRow != nil)
            (view as? ActiveTabCell)?.showNote(tocShown ? model.contentsNote : nil, height: layout.noteHeight, hovered: hoveredRow != nil)
        }
        reloadContentsCells()
    }

    /// Every row view the table holds, including those it has ready just outside the view. Asking only for what's visible left rows ready with an old rail, which came back showing it once they'd scrolled in.
    private func reloadContentsCells() {
        var (first, last) = (Int.max, -1)
        contentsTable.enumerateAvailableRowViews { _, row in
            first = min(first, row)
            last = max(last, row)
        }
        guard last >= first else { return }
        let rows = core.contentsRows(first: UInt32(first), count: UInt32(last - first + 1))
        for (offset, row) in rows.enumerated() {
            (contentsTable.view(atColumn: 0, row: first + offset, makeIfNecessary: false) as? SidebarCell)?.show(row: row, foldedActive: false, hovered: hoveredRow != nil)
        }
    }

    @objc private func tabClicked() {
        // ⌘-click and ⌃-click put a tab side by side with what's showing, or take it out (owner, 2026-11-08: "Ctrl clicking more then one pdf should enable comparison view"). Rust decides what that does.
        let flags = NSApp.currentEvent?.modifierFlags ?? []
        if !flags.intersection([.command, .control]).isEmpty {
            compareTab(table.clickedRow)
            return
        }
        tapTab(table.clickedRow)
    }

    private func compareTab(_ row: Int) {
        guard row >= 0, row < tabs.count else { return }
        _ = core.act(action: .row(row: tabs[row], adding: true))
    }

    /// What a ⌘-click on a row does, and what `recto qa compare-click` calls, rows counted as `clickRow` counts them. A contents row does what a click does.
    func compareClickRow(_ row: Int) {
        guard row >= 0 else { return }
        guard tocShown, let active = activeIndex, row > active else { return compareTab(row) }
        let inContents = row - active - 1
        if inContents < Int(model.contentsCount) {
            tapContents(inContents)
        } else {
            compareTab(row - Int(model.contentsCount))
        }
    }

    @objc private func contentsClicked() {
        let row = contentsTable.clickedRow
        if let event = NSApp.currentEvent, row >= 0, let cell = contentsTable.view(atColumn: 0, row: row, makeIfNecessary: false) as? SidebarCell, cell.isOnFold(cell.convert(event.locationInWindow, from: nil)) {
            return toggleSection(row)
        }
        tapContents(row)
    }

    /// What a click on a contents row's fold does, and what `recto qa click-row fold:N` calls.
    func toggleSection(_ inContents: Int) {
        guard inContents >= 0 else { return }
        _ = core.act(action: .chevron(first: UInt32(inContents)))
    }

    /// ← folds the section being read and → opens it, with the sidebar's list holding the keyboard: what its key calls, and `recto qa accessibility key:left`. Rust says which section, and whether it took the key.
    func foldKey(_ key: String) -> Bool {
        core.contentsFoldKey(key: key)
    }

    /// A contents row's fold action, as VoiceOver calls it, and what `recto qa accessibility fold:N` calls: the action the row's cell offers, if it offers one.
    func performFoldAction(_ inContents: Int) -> Bool {
        guard inContents >= 0, inContents < contentsTable.numberOfRows, let cell = contentsTable.view(atColumn: 0, row: inContents, makeIfNecessary: false) as? SidebarCell, let action = cell.accessibilityCustomActions()?.first else { return false }
        return action.handler?() ?? false
    }

    /// The contents rows on screen as VoiceOver has them, for QA.
    func contentsAccessibility() -> [[String: Any]] {
        let visible = contentsTable.rows(in: contentsTable.visibleRect)
        // Made if the table hasn't made them yet, as VoiceOver's asking would: a report shouldn't depend on whether a layout pass has come round (CI, 2026-11-11: none after a restart, on a slow machine).
        return (visible.location..<(visible.location + visible.length)).prefix(12).compactMap { row in
            guard let cell = contentsTable.view(atColumn: 0, row: row, makeIfNecessary: true) as? SidebarCell else { return nil }
            return ["row": row, "role": cell.accessibilityRole()?.rawValue ?? "", "label": cell.accessibilityLabel() ?? "", "expanded": cell.isAccessibilityExpanded(), "actions": (cell.accessibilityCustomActions() ?? []).map(\.name)] as [String: Any]
        }
    }

    /// The same, with rows counted down the sidebar as a person sees them.
    func clickFold(_ row: Int) {
        guard tocShown, let active = activeIndex, row > active, row - active - 1 < Int(model.contentsCount) else { return }
        toggleSection(row - active - 1)
    }

    private func tapTab(_ row: Int) {
        guard row >= 0, row < tabs.count else { return }
        _ = core.act(action: .row(row: tabs[row], adding: false))
    }

    private func saveTab(_ tabId: UInt32) {
        guard tabId != 0 else { return }
        _ = core.act(action: .menu(id: "tab.save:\(tabId)"))
    }

    /// Clicks the visible unsaved marker on visual sidebar row `row` (for `recto qa click-row save:<row>`).
    func clickTabSave(_ row: Int) {
        guard row >= 0 else { return }
        let tabIndex: Int
        if tocShown, let active = activeIndex, row > active {
            let inContents = row - active - 1
            guard inContents >= Int(model.contentsCount) else { return }
            tabIndex = row - Int(model.contentsCount)
        } else {
            tabIndex = row
        }
        guard tabIndex >= 0, tabIndex < tabs.count else { return }
        let view = table.view(atColumn: 0, row: tabIndex, makeIfNecessary: true)
        let cell = (view as? ActiveTabCell)?.tab ?? view as? SidebarCell
        if let marker = cell?.saveMarker, !marker.isHidden {
            marker.performClick(nil)
        }
    }

    /// Visual sidebar row indices and tab IDs for tab rows currently displaying an unsaved marker (Rust filters protected tabs — Astra B1 + S3).
    var unsavedTabEntries: [[String: Any]] {
        tabs.enumerated().compactMap { idx, row in
            guard row.kind == .tab, row.edited else { return nil }
            let visualRow = tocShown && activeIndex.map({ idx > $0 }) == true ? idx + Int(model.contentsCount) : idx
            return ["row": visualRow, "tab": Int(row.tab)]
        }
    }

    private func tapContents(_ row: Int) {
        guard row >= 0, let chosen = core.contentsRows(first: UInt32(row), count: 1).first else { return }
        _ = core.act(action: .row(row: chosen, adding: false))
    }

    /// What a click on a row does, and what `recto qa click-row` calls. Rows count down the sidebar as a person sees them, the contents under the active tab.
    func clickRow(_ row: Int) {
        guard row >= 0 else { return }
        guard tocShown, let active = activeIndex, row > active else { return tapTab(row) }
        let inContents = row - active - 1
        if inContents < Int(model.contentsCount) {
            tapContents(inContents)
        } else {
            tapTab(row - Int(model.contentsCount))
        }
    }

    @objc private func addClicked() {
        addPressed?()
    }

    @objc private func moreClicked() {
        performAction?("panel.toggle")
    }

    @objc private func panelItemClicked(_ sender: NSButton) {
        guard let id = sender.identifier?.rawValue else { return }
        performAction?(id)
    }

    /// Syncs the Text Tool formatting controls inside the sidebar card from Rust's `TextEditorOverlayModel.format`.
    func updateTextFormat(_ format: TextFormatModel?) {
        lastTextFormat = format
        panel?.onTextFormatAction = onTextFormatAction
        panel?.updateTextFormat(format)
    }

    /// The panel as Rust has it. It docks above the bottom bar in room taken from the list, so the height rule goes by what's left. Built only when it's opened or changed.
    private func updatePanel() {
        let next = core.panel()
        guard next != panelModel else { return }
        panelModel = next
        moreButton.isHidden = next.open
        moreButton.layer?.backgroundColor = next.open ? Theme.rowActive.cg : nil
        moreButton.contentTintColor = (next.open ? Theme.accent : Theme.textQuiet).ns
        var height: CGFloat = 0
        if next.open {
            let block = panel ?? PanelView()
            if panel == nil {
                panel = block
                view.addSubview(block)
                block.wantsLayer = true
            }
            block.onTextFormatAction = onTextFormatAction
            height = block.show(next, target: self, action: #selector(panelItemClicked(_:)), width: view.bounds.width)
            block.updateTextFormat(lastTextFormat)
        } else {
            panel?.removeFromSuperview()
            panel = nil
        }
        panelHeight = height
        frameChanged()
    }

    /// What QA reports of the panel.
    func panelReport() -> [String: Any] {
        ["open": panelModel.open, "height": panelHeight, "items": panelModel.sections.flatMap(\.items).map { ["id": $0.id, "title": $0.title, "selected": $0.selected, "enabled": $0.enabled] as [String: Any] }]
    }

    func update(_ new: SidebarView) {
        let wasPages = showingPages
        thumbnails.update()
        modeSwitch.show(pages: thumbnails.model.pagesTab, contentsTitle: thumbnails.model.labels.contentsTabTitle, pagesTitle: thumbnails.model.labels.pagesTabTitle)
        updatePanel()
        palette.refresh()
        let (oldTabCount, oldActive, oldOpen) = (tabs.count, activeIndex, model.tocOpen)
        let noteChanged = new.contentsNote != model.contentsNote
        let oldActiveTab = activeTabID
        let tabsChanged = new.tabsVersion != shownTabsVersion
        if tabsChanged {
            tabs = core.sidebarTabs()
            shownTabsVersion = new.tabsVersion
        }
        model = new
        activeIndex = new.activeIndex.map { Int($0) }.flatMap { $0 < tabs.count ? $0 : nil }
        // A row under the label may have changed. It opens again only on the next rest.
        if tabsChanged || new.contentsVersion != shownContentsVersion { reveal.isHidden = true }
        let next = core.sidebarLayout(room: room)
        find.update(core.findView(), layout: next)
        let sameTab = activeTabID == oldActiveTab
        let sameList = tabs.count == oldTabCount && new.tocOpen == oldOpen && activeIndex == oldActive && sameTab && wasPages == next.showingPages
        let heightChanged = next != layout
        layout = next
        placeLists()
        contentsTable.isHidden = !tocShown
        if !sameTab { rowShift = 0 }
        if sameList {
            // A version applied once and only once: a publish can come twice for one change, and two changes can come as one pull.
            if new.contentsVersion == shownContentsVersion {
                reloadContentsCells()
            } else if new.contentsVersion == shownContentsVersion + 1 {
                applyRowChange(new)
            } else {
                keepingScrollAccount { contentsTable.reloadData() }
            }
            if heightChanged {
                // The area's height moved with the count, and that can clamp the scroll.
                keepingScrollAccount { table.reloadData() }
            } else if tabsChanged || noteChanged {
                reloadCells()
            }
        } else {
            table.reloadData()
            contentsTable.reloadData()
            if let active = activeIndex { table.scrollRowToVisible(active) }
        }
        shownContentsVersion = new.contentsVersion
        revealPlace()
        contentsThumb.refresh()
        tabsThumb.refresh()
    }

    private var activeTabID: UInt32? { activeIndex.flatMap { $0 < tabs.count ? tabs[$0].tab : nil } }

    /// Whatever this does to the scroll, by clamping it or otherwise, Rust and QA hear of as rows moving and not as anyone scrolling.
    private func keepingScrollAccount(_ work: () -> Void) {
        let before = contentsY
        work()
        let moved = contentsY - before
        if moved != 0 {
            rowShift += moved
            core.contentsShifted(by: moved)
        }
    }

    /// Rust's rule says whether the place being read needs bringing into view, and how. A resize changes the height with the table not laid out yet, so the height is the rule's, not the view's.
    private func revealPlace() {
        guard tocShown else {
            frames?.stop()
            if core.contentsIsMoving() { core.contentsUserScrolled() }
            return
        }
        table.layoutSubtreeIfNeeded()
        switch core.contentsReached(row: model.contentsCurrent, scrollY: contentsY, height: contentsHeight, reduceMotion: shouldReduceMotion) {
        case .stay:
            break
        case let .setTo(y):
            frames?.stop()
            setContentsY(y)
        case .move:
            frames?.start()
        }
    }

    /// Rows opened or closed as the reader moved. Rust's rule says whether the scroll takes it up, in the same transaction so that what stays still does. If not, they fade over, and with Reduce Motion they don't. Whatever else moves the scroll, as a shorter list clamps it, counts the same.
    private func applyRowChange(_ new: SidebarView) {
        let from = Int(new.contentsChangedFrom)
        let (removed, inserted) = (Int(new.contentsRemoved), Int(new.contentsInserted))
        keepingScrollAccount {
            let before = contentsY
            if let by = core.contentsRowChange(scrollY: before, from: new.contentsChangedFrom, removed: new.contentsRemoved, inserted: new.contentsInserted, placeShift: new.contentsPlaceShift) {
                // Rows going in the view, with no slide to show it, fade over. A layer the size of the view for a moment, and it's gone.
                if !shouldReduceMotion, Int(before / layout.contentsRow) < from + removed, Double(from) * layout.contentsRow < before + contentsHeight {
                    let fade = CATransition()
                    fade.type = .fade
                    fade.duration = 0.15
                    contentsScroll.layer?.add(fade, forKey: "rows")
                    fadeUntil = CACurrentMediaTime() + fade.duration
                }
                contentsTable.reloadData()
                setContentsY(before + by)
                return
            }
            // They fade over, a layer the size of the view for a moment, and not by the table's own row animations: on macOS 27 a row view animated out, or in, is kept for good with its cell, by an observer AppKit gives each view (`-[NSView _commonAwake]`, in `leaks --traceTree`), so a day of sections opening and closing grew without end (`comparisons_leave_no_views_behind`). With Reduce Motion they just change.
            if !shouldReduceMotion, removed + inserted > 0 {
                let fade = CATransition()
                fade.type = .fade
                fade.duration = NSAnimationContext.current.duration
                contentsScroll.layer?.add(fade, forKey: "rows")
                rowsUntil = CACurrentMediaTime() + fade.duration
            }
            contentsTable.beginUpdates()
            if removed > 0 { contentsTable.removeRows(at: IndexSet(from..<(from + removed)), withAnimation: []) }
            if inserted > 0 { contentsTable.insertRows(at: IndexSet(from..<(from + inserted)), withAnimation: []) }
            contentsTable.endUpdates()
            // The rail and which row is the place are about every row, and they're drawn from Rust's model.
            reloadContentsCells()
        }
    }

    func appearanceChanged() {
        view.layer?.backgroundColor = Theme.sidebar.cg
        palette.view.layer?.backgroundColor = Theme.sidebar.cg
        palette.appearanceChanged()
        find.appearanceChanged()
        modeSwitch.applyLook()
        thumbnails.appearanceChanged()
        contentsThumb.refresh()
        tabsThumb.refresh()
        addButton.contentTintColor = Theme.textQuiet.ns
        moreButton.contentTintColor = (panelModel.open ? Theme.accent : Theme.textQuiet).ns
        moreButton.layer?.backgroundColor = panelModel.open ? Theme.rowActive.cg : nil
        // Its colours are the window's too.
        if panelModel.open, let panel {
            panelHeight = panel.show(panelModel, target: self, action: #selector(panelItemClicked(_:)), width: view.bounds.width)
        }
        reloadCells()
    }

    func numberOfRows(in tableView: NSTableView) -> Int {
        tableView === contentsTable ? Int(model.tocOpen ? model.contentsCount : 0) : tabs.count
    }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        if tableView === contentsTable { return layout.contentsRow }
        return layout.tabRow + (row == activeIndex ? modeBarHeight + noteHeight + contentsHeight : 0)
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        if tableView === contentsTable {
            let cell = reused(tableView, "contents")
            if let chosen = core.contentsRows(first: UInt32(row), count: 1).first {
                cell.show(row: chosen, foldedActive: false, hovered: hoveredRow != nil)
            }
            return cell
        }
        let tab = tabs[row]
        if row == activeIndex {
            let id = NSUserInterfaceItemIdentifier("active")
            let holder = tableView.makeView(withIdentifier: id, owner: self) as? ActiveTabCell ?? {
                let made = ActiveTabCell(frame: .zero)
                made.identifier = id
                return made
            }()
            holder.holdModeSwitch(modeBarHeight > 0 ? modeSwitch : nil, height: modeBarHeight)
            let held: NSView? = if showingPages && contentsHeight > 0 {
                thumbnails.scroll
            } else if !showingPages && contentsHeight > 0 {
                contentsScroll
            } else {
                nil
            }
            if held !== contentsScroll { contentsScroll.removeFromSuperview() }
            if held !== thumbnails.scroll { thumbnails.scroll.removeFromSuperview() }
            holder.hold(held, tabHeight: layout.tabRow)
            lastHold = (row, contentsHeight, held != nil)
            holder.showNote(!showingPages && model.tocOpen ? model.contentsNote : nil, height: layout.noteHeight, hovered: hoveredRow != nil)
            holder.note.clicked = { [weak self] in self?.clickNote() }
            holder.tab.tabSaveTooltip = tabSaveTooltip
            holder.tab.savePressed = { [weak self] tabId in self?.saveTab(tabId) }
            holder.tab.show(row: tab, foldedActive: !model.tocOpen && !showingPages, hovered: hoveredRow != nil)
            return holder
        }
        let cell = reused(tableView, "tab")
        cell.show(row: tab, foldedActive: !model.tocOpen, hovered: hoveredRow != nil)
        return cell
    }

    private func reused(_ tableView: NSTableView, _ name: String) -> SidebarCell {
        let id = NSUserInterfaceItemIdentifier(name)
        if let cell = tableView.makeView(withIdentifier: id, owner: self) as? SidebarCell { return cell }
        let made = SidebarCell(frame: .zero)
        made.identifier = id
        made.noticeMark = noticeMark
        made.tabSaveTooltip = tabSaveTooltip
        if tableView === table {
            made.savePressed = { [weak self] tabId in self?.saveTab(tabId) }
        }
        if tableView === contentsTable {
            // Where the row is now, as cells are reused: the fold of what it shows.
            made.foldPressed = { [weak self, weak made] in
                MainActor.assumeIsolated {
                    guard let self, let made else { return }
                    let row = self.contentsTable.row(for: made)
                    if row >= 0 { self.core.foldAction(first: UInt32(row)) }
                }
            }
        }
        return made
    }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool { false }

    /// Cross-Document Tab Drag (Edit Mode M5 + Astra S7): validates an authenticated process-local drag nonce
    /// bound to the originating tab & map version before accepting a cross-tab copy drop.
    func tableView(_ tableView: NSTableView, validateDrop info: any NSDraggingInfo, proposedRow row: Int, proposedDropOperation dropOperation: NSTableView.DropOperation) -> NSDragOperation {
        guard tableView === table, row >= 0, row < tabs.count else { return [] }
        guard let raw = info.draggingPasteboard.string(forType: PageThumbTable.internalDragType),
              let drag = PageDragAuth.shared.verify(raw)
        else { return [] }
        let target = tabs[row]
        guard target.kind == .tab, target.tab != 0, target.tab != drag.tab else { return [] }
        tableView.setDropRow(row, dropOperation: .on)
        return .copy
    }

    func tableView(_ tableView: NSTableView, acceptDrop info: any NSDraggingInfo, row: Int, dropOperation: NSTableView.DropOperation) -> Bool {
        guard tableView === table, row >= 0, row < tabs.count else { return false }
        guard let raw = info.draggingPasteboard.string(forType: PageThumbTable.internalDragType),
              let drag = PageDragAuth.shared.verify(raw)
        else { return false }
        let target = tabs[row]
        guard target.kind == .tab, target.tab != 0, target.tab != drag.tab else { return false }
        _ = core.act(action: .textEdit(op: "page_transfer", text: "\(drag.tab):\(target.tab):\(drag.mapVersion)", x: 0, y: 0, flags: 0))
        return true
    }

    /// A contents row's right-click: Rust's list for the row, drawn. Nothing for a place with no row, or a row Rust offers nothing for.
    func contentsMenu(row: Int) -> NSMenu? {
        guard row >= 0, let chosen = core.contentsRows(first: UInt32(row), count: 1).first else { return nil }
        let entries = core.contentsMenu(row: chosen)
        if entries.isEmpty { return nil }
        let menu = NSMenu()
        for entry in entries {
            let item = menu.addItem(withTitle: entry.title, action: #selector(contentsMenuChosen(_:)), keyEquivalent: "")
            item.target = self
            item.representedObject = entry.id
        }
        menuRow = chosen
        return menu
    }

    @objc func contentsMenuChosen(_ sender: NSMenuItem) {
        guard let row = menuRow else { return }
        _ = core.act(action: .copyLink(row: row))
    }
}


/// The sidebar's scroll thumb: slim, quiet, always shown while there's something to scroll, with no track behind it, over the list's right margin rather than beside it, whatever the system's "show scroll bars" setting (owner, 2026-11-07: "the scroll thumb always visible, the rail always hidden"). A view of its own over the scroll view, as AppKit's overlay scroller fades by itself and isn't drawn into a QA shot. Its widths and colours are Rust's, `recto_session::SCROLL_THUMB`, the same as the page area's. It takes the pointer across a strip wider than it looks, and widens a little under the pointer or while dragged, as the system's does. Dragging it, or clicking above or below it, scrolls as the scroll view would.
final class ThumbView: NSView {
    @MainActor static var look: ScrollThumbLook?
    /// Its opacity with Increase Contrast on, and what VoiceOver hears of it: Rust's.
    @MainActor static var contrast: ThumbContrast?
    @MainActor static var access: ((String, Double) -> ThumbAccess)?
    /// As the system says, or what QA set.
    @MainActor static var increaseContrast: Bool? {
        didSet { NotificationCenter.default.post(name: contrastChanged, object: nil) }
    }
    static let contrastChanged = Notification.Name("RectoThumbContrastChanged")
    @MainActor static var contrastOn: Bool { increaseContrast ?? NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast }

    /// What every thumb takes from Rust, once.
    @MainActor static func configure(_ core: AppCore) {
        if look == nil { look = core.scrollThumb() }
        if contrast == nil { contrast = core.thumbContrast() }
        if access == nil { access = { core.thumbAccess(list: $0, fraction: $1) } }
    }

    /// Which list it scrolls, by Rust's name for it: `contents`, `tabs`, `find` or `pages`.
    var list = "list"
    private(set) weak var scrollView: NSScrollView?
    private var hovering = false
    private var dragging: (start: CGFloat, origin: CGFloat)?
    private var area: NSTrackingArea?
    /// Told when the reader moves the list with it, as a wheel would.
    var userScrolled: (() -> Void)?
    /// Room at the top it keeps clear of, as the page area's does for the agent icon and the zoom level.
    var topInset: CGFloat = 0 {
        didSet { if topInset != oldValue { refresh() } }
    }
    /// How far the view may scroll past the document's top and its end, in the document's points: the page area's margin past each end.
    var room: () -> (top: CGFloat, bottom: CGFloat) = { (0, 0) }
    /// How it moves the view, if not as below: the page area's goes as the reader's own scroll.
    var scrollTo: ((CGFloat) -> Void)?

    override var isFlipped: Bool { true }
    override var isOpaque: Bool { false }

    /// Puts it over a scroll view's right edge and keeps it to what that shows.
    func attach(to scrollView: NSScrollView) {
        self.scrollView = scrollView
        scrollView.addSubview(self)
        scrollView.postsFrameChangedNotifications = true
        scrollView.contentView.postsBoundsChangedNotifications = true
        scrollView.contentView.postsFrameChangedNotifications = true
        scrollView.documentView?.postsFrameChangedNotifications = true
        var watched: [(NSNotification.Name, NSView)] = [(NSView.boundsDidChangeNotification, scrollView.contentView), (NSView.frameDidChangeNotification, scrollView.contentView), (NSView.frameDidChangeNotification, scrollView)]
        if let document = scrollView.documentView { watched.append((NSView.frameDidChangeNotification, document)) }
        for (name, object) in watched {
            NotificationCenter.default.addObserver(self, selector: #selector(moved), name: name, object: object)
        }
        NotificationCenter.default.addObserver(self, selector: #selector(contrastMoved), name: Self.contrastChanged, object: nil)
        NSWorkspace.shared.notificationCenter.addObserver(self, selector: #selector(contrastMoved), name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        refresh()
    }

    @objc private func moved() { refresh() }
    @objc private func contrastMoved() { needsDisplay = true }

    /// The document grew or shrank, or the view moved or was resized: look again. A scroll view lays out its own parts and not others', so the strip is put along its edge here.
    func refresh() {
        if let scrollView {
            let width = CGFloat(Self.look?.hitWidth ?? 12)
            let strip = NSRect(x: scrollView.bounds.width - width, y: 0, width: width, height: scrollView.bounds.height)
            if frame != strip { frame = strip }
        }
        isHidden = knob() == nil
        needsDisplay = true
    }

    /// Where the thumb is, in this view, or nothing with nothing to scroll.
    func knob() -> NSRect? {
        guard let scrollView, scrollView.superview != nil, let document = scrollView.documentView, let look = Self.look else { return nil }
        let visible = scrollView.contentView.bounds.height
        // A table's frame can stay taller than its rows after the area it's in has shrunk, so its rows are what count.
        let extra = room()
        let total = ((document as? NSTableView).map { table in table.numberOfRows > 0 ? table.rect(ofRow: table.numberOfRows - 1).maxY : 0 } ?? document.frame.height) + extra.top + extra.bottom
        guard total > visible + 0.5, visible > 0, bounds.height - topInset > CGFloat(look.minLength) + 4 else { return nil }
        let width = CGFloat(hovering || dragging != nil ? look.hoverWidth : look.width)
        let room = bounds.height - 4 - topInset
        let length = min(max(room * visible / total, CGFloat(look.minLength)), room)
        let along = min(max((scrollView.contentView.bounds.minY + extra.top) / (total - visible), 0), 1)
        return NSRect(x: bounds.maxX - CGFloat(look.inset) - width, y: topInset + 2 + (room - length) * along, width: width, height: length)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let look = Self.look, let place = knob(), (scrollView?.bounds.height ?? 0) == bounds.height else {
            // The scroll view was resized since the strip was put along it: put it again, and draw then.
            if scrollView != nil { DispatchQueue.main.async { [weak self] in self?.refresh() } }
            return
        }
        Theme.rgb(Theme.dark ? look.darkRgb : look.lightRgb).withAlphaComponent(CGFloat(alpha(look))).setFill()
        NSBezierPath(roundedRect: place, xRadius: place.width / 2, yRadius: place.width / 2).fill()
    }

    /// How strong it's drawn now: by light or dark, the pointer, and Increase Contrast.
    private func alpha(_ look: ScrollThumbLook) -> Double { Self.alpha(look, strong: hovering || dragging != nil) }

    /// The same for any thumb, strong with the pointer on it or dragging it.
    static func alpha(_ look: ScrollThumbLook, strong: Bool) -> Double {
        let dark = Theme.dark
        if contrastOn, let contrast = contrast {
            return dark ? (strong ? contrast.darkHoverAlpha : contrast.darkAlpha) : (strong ? contrast.lightHoverAlpha : contrast.lightAlpha)
        }
        return dark ? (strong ? look.darkHoverAlpha : look.darkAlpha) : (strong ? look.lightHoverAlpha : look.lightAlpha)
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if area == nil {
            let made = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInActiveApp, .inVisibleRect], owner: self, userInfo: nil)
            addTrackingArea(made)
            area = made
        }
    }

    override func mouseEntered(with event: NSEvent) {
        hovering = true
        needsDisplay = true
    }

    override func mouseExited(with event: NSEvent) {
        hovering = false
        needsDisplay = true
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        isHidden ? nil : super.hitTest(point)
    }

    override func mouseDown(with event: NSEvent) {
        guard let scrollView, let place = knob() else { return }
        let point = convert(event.locationInWindow, from: nil)
        if place.insetBy(dx: -8, dy: 0).contains(point) {
            dragging = (point.y, scrollView.contentView.bounds.minY)
        } else {
            // Above or below the thumb: a page that way, as a scroller's track does.
            step(point.y < place.minY ? -1 : 1)
        }
        needsDisplay = true
    }

    override func mouseDragged(with event: NSEvent) {
        guard let scrollView, let dragging, let document = scrollView.documentView, let place = knob() else { return }
        let point = convert(event.locationInWindow, from: nil)
        let travel = bounds.height - 4 - topInset - place.height
        guard travel > 0 else { return }
        let extra = room()
        let total = document.frame.height + extra.top + extra.bottom - scrollView.contentView.bounds.height
        scroll(to: dragging.origin + (point.y - dragging.start) / travel * total)
    }

    override func mouseUp(with event: NSEvent) {
        dragging = nil
        needsDisplay = true
    }

    /// Moves the list, as the reader's own scroll.
    func scroll(to y: CGFloat) {
        guard let scrollView else { return }
        userScrolled?()
        if let scrollTo { return scrollTo(y) }
        let clip = scrollView.contentView
        clip.setBoundsOrigin(clip.constrainBoundsRect(NSRect(origin: NSPoint(x: clip.bounds.minX, y: y), size: clip.bounds.size)).origin)
        scrollView.reflectScrolledClipView(clip)
    }

    /// What QA reports of it.
    var report: [String: Any] {
        refresh()
        let place = knob()
        let said = spoken()
        return ["shown": !isHidden && place != nil, "hit_width": frame.width, "thumb_width": place?.width ?? 0, "thumb_length": place?.height ?? 0, "thumb_top": place?.minY ?? 0, "right_gap": place.map { bounds.maxX - $0.maxX } ?? 0,
                "increase_contrast": MainActor.assumeIsolated { Self.contrastOn }, "alpha": MainActor.assumeIsolated { Self.look.map(alpha) ?? 0 },
                "accessibility": ["role": accessibilityRole()?.rawValue ?? "", "orientation": accessibilityOrientation() == .vertical ? "vertical" : "other", "label": said?.label ?? "", "value": said?.value ?? 0, "value_text": said?.valueText ?? ""] as [String: Any]]
    }
}
