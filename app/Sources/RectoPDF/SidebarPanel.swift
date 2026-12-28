import AppKit
import QuartzCore

/// Modern, hover-responsive button used inside the compact sidebar tool card (`PanelView`).
/// Zero policy or wording lives here — Rust supplies `title`, `symbol`, `help`, `selected`, `enabled`, and `destructive`.
@MainActor final class SidebarPanelButton: NSButton {
    enum Look {
        case readingAction(accentIcon: Bool)
        case primaryCapsule
        case segment
        case actionCell
        case utilityIcon
    }

    private let item: PanelItem
    private let look: Look
    private var compact = false
    private var hovered = false
    private var pressed = false
    private var tracking: NSTrackingArea?

    private var shownTitle: String {
        (compact && !item.compactTitle.isEmpty) ? item.compactTitle : item.title
    }

    func setCompact(_ isCompact: Bool) {
        guard compact != isCompact else { return }
        compact = isCompact
        applyLook()
    }

    init(item: PanelItem, look: Look, target: AnyObject, action: Selector) {
        self.item = item
        self.look = look
        super.init(frame: .zero)
        self.target = target
        self.action = action
        self.identifier = NSUserInterfaceItemIdentifier(item.id)
        self.isBordered = false
        self.imageHugsTitle = true
        self.wantsLayer = true
        self.isEnabled = item.enabled
        self.toolTip = item.help.isEmpty ? item.title : item.help
        self.setAccessibilityLabel(item.help.isEmpty ? item.title : item.help)
        if case .segment = look {
            self.setAccessibilityRole(.radioButton)
            self.setAccessibilityValue(item.selected ? 1 : 0)
        } else if case .utilityIcon = look {
            self.setAccessibilityValue(item.selected ? 1 : 0)
        }
        applyLook()
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: bounds, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) {
        guard isEnabled else { return }
        hovered = true
        applyLook()
    }

    override func mouseExited(with event: NSEvent) {
        hovered = false
        pressed = false
        applyLook()
    }

    override func mouseDown(with event: NSEvent) {
        guard isEnabled else { return }
        pressed = true
        applyLook()
        super.mouseDown(with: event)
        pressed = false
        applyLook()
    }

    private func symbolImage(pointSize: CGFloat, weight: NSFont.Weight = .regular) -> NSImage? {
        guard !item.symbol.isEmpty else { return nil }
        let cfg = NSImage.SymbolConfiguration(pointSize: pointSize, weight: weight)
        let img = NSImage(systemSymbolName: item.symbol, accessibilityDescription: item.help.isEmpty ? item.title : item.help)?
            .withSymbolConfiguration(cfg)
        img?.isTemplate = true
        return img
    }

    func applyLook() {
        let disabledAlpha: CGFloat = 0.40
        let quietColor = Theme.textQuiet.ns.withAlphaComponent(item.enabled ? 1.0 : disabledAlpha)
        let bodyColor = item.enabled ? Theme.textBody.ns : Theme.textQuiet.ns.withAlphaComponent(disabledAlpha)
        let destructiveActive = item.destructive && item.enabled && (hovered || pressed)

        switch look {
        case .primaryCapsule:
            layer?.cornerRadius = 13
            let base = Theme.buttonFill.ns
            layer?.backgroundColor = (pressed ? base.blended(withFraction: 0.16, of: .black) ?? base : hovered ? base.blended(withFraction: 0.08, of: .white) ?? base : base).cgColor
            image = nil
            attributedTitle = NSAttributedString(string: shownTitle, attributes: [
                .font: NSFont.systemFont(ofSize: 12, weight: .semibold),
                .foregroundColor: NSColor.white,
            ])

        case .segment:
            layer?.cornerRadius = 5
            if item.selected {
                layer?.backgroundColor = Theme.segmentSelected.cg
                layer?.borderColor = Theme.panelBorder.ns.withAlphaComponent(Theme.dark ? 0.5 : 0.65).cgColor
                layer?.borderWidth = 0.5
            } else if hovered && item.enabled {
                layer?.backgroundColor = Theme.rowActive.ns.withAlphaComponent(0.55).cgColor
                layer?.borderWidth = 0
            } else {
                layer?.backgroundColor = nil
                layer?.borderWidth = 0
            }
            image = nil
            let fg = item.selected ? (item.enabled ? Theme.textStrong.ns : quietColor) : quietColor
            attributedTitle = NSAttributedString(string: shownTitle, attributes: [
                .font: NSFont.systemFont(ofSize: 12, weight: item.selected ? .semibold : .medium),
                .foregroundColor: fg,
            ])

        case let .readingAction(accentIcon):
            layer?.cornerRadius = 6
            if item.selected {
                layer?.backgroundColor = Theme.accent.ns.withAlphaComponent(Theme.dark ? 0.22 : 0.12).cgColor
            } else if pressed {
                layer?.backgroundColor = Theme.rowActive.ns.withAlphaComponent(0.95).cgColor
            } else if hovered {
                layer?.backgroundColor = Theme.rowActive.ns.withAlphaComponent(0.65).cgColor
            } else {
                layer?.backgroundColor = nil
            }
            let fg = item.selected ? Theme.accent.ns : (accentIcon && item.enabled ? Theme.textStrong.ns : bodyColor)
            let iconColor = (item.selected || (accentIcon && item.enabled)) ? Theme.accent.ns : bodyColor
            if let img = symbolImage(pointSize: 13, weight: .medium) {
                image = img
                imagePosition = .imageLeading
                contentTintColor = iconColor
            } else {
                image = nil
                imagePosition = .noImage
            }
            attributedTitle = NSAttributedString(string: " " + shownTitle, attributes: [
                .font: NSFont.systemFont(ofSize: 12, weight: (accentIcon || item.selected) ? .medium : .regular),
                .foregroundColor: fg,
            ])

        case .actionCell:
            layer?.cornerRadius = 6
            if pressed {
                layer?.backgroundColor = (destructiveActive ? Theme.destructive.ns.withAlphaComponent(0.14) : Theme.rowActive.ns).cgColor
            } else if hovered {
                layer?.backgroundColor = (destructiveActive ? Theme.destructive.ns.withAlphaComponent(0.09) : Theme.rowActive.ns.withAlphaComponent(0.65)).cgColor
            } else {
                layer?.backgroundColor = nil
            }
            let fg = destructiveActive ? Theme.destructive.ns : bodyColor
            if let img = symbolImage(pointSize: 15, weight: .regular) {
                image = img
                imagePosition = .imageAbove
                contentTintColor = fg
            } else {
                image = nil
                imagePosition = .noImage
            }
            let para = NSMutableParagraphStyle()
            para.alignment = .center
            para.lineBreakMode = .byTruncatingTail
            attributedTitle = NSAttributedString(string: shownTitle, attributes: [
                .font: NSFont.systemFont(ofSize: 11, weight: .regular),
                .foregroundColor: destructiveActive ? Theme.destructive.ns : (item.enabled ? Theme.textBody.ns : quietColor),
                .paragraphStyle: para,
            ])

        case .utilityIcon:
            layer?.cornerRadius = 6
            if item.selected {
                layer?.backgroundColor = Theme.accent.ns.withAlphaComponent(Theme.dark ? 0.22 : 0.14).cgColor
            } else if pressed {
                layer?.backgroundColor = Theme.rowActive.ns.cgColor
            } else if hovered {
                layer?.backgroundColor = Theme.rowActive.ns.withAlphaComponent(0.65).cgColor
            } else {
                layer?.backgroundColor = nil
            }
            let fg = item.selected ? Theme.accent.ns : bodyColor
            if let img = symbolImage(pointSize: 13.5, weight: .regular) {
                image = img
                imagePosition = .imageOnly
                contentTintColor = fg
                title = ""
            } else {
                image = nil
                imagePosition = .noImage
                attributedTitle = NSAttributedString(string: item.title, attributes: [
                    .font: NSFont.systemFont(ofSize: 11),
                    .foregroundColor: fg,
                ])
            }
        }
    }
}

/// Clean, compact Text formatting strip docked inside the Edit Mode card when the Text tool is active
/// (owner, 2026-12-28): embedded-only Font menu with "Add Font to PDF…" submenu, compact size pill, and
/// editorial colour swatches. Zero font lists or policy live here — everything comes from Rust's `TextFormatModel`.
@MainActor final class TextFormatBarView: FlippedView {
    var onAction: ((String, String, UInt32) -> Void)?

    private let fontButton = NSButton(title: "", target: nil, action: nil)
    private let sizePill = FlippedView()
    private let sizeDownBtn = NSButton(title: "", target: nil, action: nil)
    private let sizeLabel = TextLine()
    private let sizeUpBtn = NSButton(title: "", target: nil, action: nil)
    private let swatchStrip = FlippedView()
    private var swatchButtons: [SwatchButton] = []
    private var format: TextFormatModel?

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true

        fontButton.isBordered = false
        fontButton.wantsLayer = true
        fontButton.layer?.cornerRadius = 6
        fontButton.layer?.borderWidth = 0.5
        fontButton.imagePosition = .imageTrailing
        fontButton.imageHugsTitle = false
        fontButton.alignment = .left
        fontButton.target = self
        fontButton.action = #selector(openFontMenu)
        addSubview(fontButton)

        sizePill.wantsLayer = true
        sizePill.layer?.cornerRadius = 6
        sizePill.layer?.borderWidth = 0.5
        addSubview(sizePill)

        for (btn, sym, sel) in [
            (sizeDownBtn, "minus", #selector(stepDown)),
            (sizeUpBtn, "plus", #selector(stepUp)),
        ] {
            btn.isBordered = false
            btn.wantsLayer = true
            btn.layer?.cornerRadius = 4
            let cfg = NSImage.SymbolConfiguration(pointSize: 10, weight: .semibold)
            let img = NSImage(systemSymbolName: sym, accessibilityDescription: nil)?.withSymbolConfiguration(cfg)
            img?.isTemplate = true
            btn.image = img
            btn.imagePosition = .imageOnly
            btn.target = self
            btn.action = sel
            sizePill.addSubview(btn)
        }
        sizePill.addSubview(sizeLabel)

        swatchStrip.wantsLayer = true
        swatchStrip.layer?.cornerRadius = 6
        swatchStrip.layer?.borderWidth = 0.5
        addSubview(swatchStrip)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func update(_ next: TextFormatModel?) {
        format = next
        applyAppearance()
        rebuildSwatches()
        needsLayout = true
    }

    func applyAppearance() {
        let enabled = format?.enabled ?? false
        let bg = Theme.segmentTrack.cg
        let border = Theme.panelBorder.ns.withAlphaComponent(Theme.dark ? 0.55 : 0.75).cgColor
        fontButton.layer?.backgroundColor = bg
        fontButton.layer?.borderColor = border
        sizePill.layer?.backgroundColor = bg
        sizePill.layer?.borderColor = border
        swatchStrip.layer?.backgroundColor = bg
        swatchStrip.layer?.borderColor = border

        let fg = enabled ? Theme.textStrong.ns : Theme.textQuiet.ns.withAlphaComponent(0.65)
        let titleText = format?.selectedFontLabel ?? "Font"
        let para = NSMutableParagraphStyle()
        para.lineBreakMode = .byTruncatingTail
        fontButton.attributedTitle = NSAttributedString(
            string: "  " + titleText,
            attributes: [
                .font: NSFont.systemFont(ofSize: 11.5, weight: .medium),
                .foregroundColor: fg,
                .paragraphStyle: para,
            ]
        )
        let chevCfg = NSImage.SymbolConfiguration(pointSize: 9.5, weight: .semibold)
        let chev = NSImage(systemSymbolName: "chevron.up.chevron.down", accessibilityDescription: nil)?.withSymbolConfiguration(chevCfg)
        chev?.isTemplate = true
        fontButton.image = chev
        fontButton.contentTintColor = enabled ? Theme.textQuiet.ns : Theme.textQuiet.ns.withAlphaComponent(0.45)
        fontButton.isEnabled = (format != nil)
        fontButton.toolTip = format?.fontMenuLabel ?? "Fonts in this PDF"

        let sizeStr = format?.sizeLabel ?? "12 pt"
        sizeLabel.set(sizeStr, font: .monospacedDigitSystemFont(ofSize: 11, weight: .medium), color: fg, alignment: .center)
        sizeDownBtn.isEnabled = format?.canShrink ?? false
        sizeUpBtn.isEnabled = format?.canGrow ?? false
        sizeDownBtn.contentTintColor = sizeDownBtn.isEnabled ? Theme.textBody.ns : Theme.textQuiet.ns.withAlphaComponent(0.35)
        sizeUpBtn.contentTintColor = sizeUpBtn.isEnabled ? Theme.textBody.ns : Theme.textQuiet.ns.withAlphaComponent(0.35)
        sizeDownBtn.toolTip = format?.sizeDownHelp ?? "Decrease font size"
        sizeUpBtn.toolTip = format?.sizeUpHelp ?? "Increase font size"

        for btn in swatchButtons {
            btn.refreshAppearance()
        }
    }

    private func rebuildSwatches() {
        swatchButtons.forEach { $0.removeFromSuperview() }
        swatchButtons = []
        guard let format else { return }
        for swatch in format.swatches {
            let btn = SwatchButton(swatch: swatch, enabled: format.enabled) { [weak self] hex, rgb in
                self?.onAction?("set_color", hex, rgb)
            }
            swatchButtons.append(btn)
            swatchStrip.addSubview(btn)
        }
    }

    override func layout() {
        super.layout()
        let w = bounds.width
        guard w > 40 else { return }
        let row1H: CGFloat = 26
        let gapY: CGFloat = 6
        let row2H: CGFloat = 26
        let pillW: CGFloat = w < 195 ? 74 : 84
        let colGap: CGFloat = 6
        let fontW = max(w - pillW - colGap, 60)

        fontButton.frame = NSRect(x: 0, y: 0, width: fontW, height: row1H)
        sizePill.frame = NSRect(x: fontW + colGap, y: 0, width: pillW, height: row1H)
        let stepW: CGFloat = 22
        sizeDownBtn.frame = NSRect(x: 1, y: 1, width: stepW, height: row1H - 2)
        sizeUpBtn.frame = NSRect(x: pillW - stepW - 1, y: 1, width: stepW, height: row1H - 2)
        let lblW = max(pillW - stepW * 2 - 2, 24)
        sizeLabel.frame = NSRect(x: stepW + 1, y: floor((row1H - 14) / 2), width: lblW, height: 14)

        let row2Y = row1H + gapY
        swatchStrip.frame = NSRect(x: 0, y: row2Y, width: w, height: row2H)
        let count = swatchButtons.count
        if count > 0 {
            let side: CGFloat = 22
            let insetX: CGFloat = 8
            let avail = max(w - insetX * 2, side)
            let spacing = count > 1 ? (avail - side * CGFloat(count)) / CGFloat(count - 1) : 0
            let y = floor((row2H - side) / 2)
            for (i, btn) in swatchButtons.enumerated() {
                btn.frame = NSRect(x: insetX + CGFloat(i) * (side + max(spacing, 2)), y: y, width: side, height: side)
            }
        }
    }

    @objc private func stepDown() {
        onAction?("set_size", "-1", 0)
    }

    @objc private func stepUp() {
        onAction?("set_size", "+1", 0)
    }

    @objc private func openFontMenu() {
        guard let format else { return }
        let menu = NSMenu(title: format.fontMenuLabel)
        menu.autoenablesItems = false

        let header = NSMenuItem(title: format.fontMenuLabel, action: nil, keyEquivalent: "")
        header.isEnabled = false
        menu.addItem(header)

        for opt in format.availableFonts {
            let mi = NSMenuItem(title: opt.label, action: #selector(pickFont(_:)), keyEquivalent: "")
            mi.target = self
            mi.representedObject = opt.id
            mi.state = (opt.id == format.selectedFont && format.hasDraft) ? .on : .off
            mi.isEnabled = format.enabled
            menu.addItem(mi)
        }

        if !format.addableFonts.isEmpty {
            menu.addItem(.separator())
            let subItem = NSMenuItem(title: format.addFontLabel, action: nil, keyEquivalent: "")
            let subMenu = NSMenu(title: format.addFontLabel)
            subMenu.autoenablesItems = false
            for opt in format.addableFonts {
                let addMi = NSMenuItem(title: opt.label, action: #selector(pickAddFont(_:)), keyEquivalent: "")
                addMi.target = self
                addMi.representedObject = opt.id
                addMi.isEnabled = true
                subMenu.addItem(addMi)
            }
            subItem.submenu = subMenu
            subItem.isEnabled = true
            menu.addItem(subItem)
        }

        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: fontButton.bounds.height + 2), in: fontButton)
    }

    @objc private func pickFont(_ sender: NSMenuItem) {
        guard let id = sender.representedObject as? String else { return }
        onAction?("set_font", id, 0)
    }

    @objc private func pickAddFont(_ sender: NSMenuItem) {
        guard let id = sender.representedObject as? String else { return }
        onAction?("add_font", id, 0)
    }
}

/// Crisp circular colour swatch button with active selection ring and hover ring.
@MainActor private final class SwatchButton: NSButton {
    private let swatch: TextColorSwatch
    private let enabledFlag: Bool
    private let onPick: (String, UInt32) -> Void
    private var hovered = false
    private var tracking: NSTrackingArea?

    init(swatch: TextColorSwatch, enabled: Bool, onPick: @escaping (String, UInt32) -> Void) {
        self.swatch = swatch
        self.enabledFlag = enabled
        self.onPick = onPick
        super.init(frame: .zero)
        isBordered = false
        title = ""
        wantsLayer = true
        isEnabled = enabled
        toolTip = swatch.label
        setAccessibilityLabel(swatch.label)
        setAccessibilityValue(swatch.selected ? 1 : 0)
        target = self
        action = #selector(clicked)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: bounds, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) {
        guard isEnabled else { return }
        hovered = true
        needsDisplay = true
    }

    override func mouseExited(with event: NSEvent) {
        hovered = false
        needsDisplay = true
    }

    func refreshAppearance() {
        needsDisplay = true
    }

    @objc private func clicked() {
        onPick(swatch.hex, swatch.rgb)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        let alpha: CGFloat = enabledFlag ? 1.0 : 0.42
        let center = CGPoint(x: bounds.midX, y: bounds.midY)
        let dotR: CGFloat = 6.5

        if swatch.selected || hovered {
            let ringR = dotR + 2.5
            let ringRect = CGRect(x: center.x - ringR, y: center.y - ringR, width: ringR * 2, height: ringR * 2)
            let ringColor = swatch.selected
                ? Theme.accent.ns.withAlphaComponent(alpha)
                : Theme.textQuiet.ns.withAlphaComponent(0.55 * alpha)
            ctx.setStrokeColor(ringColor.cgColor)
            ctx.setLineWidth(swatch.selected ? 1.75 : 1.0)
            ctx.strokeEllipse(in: ringRect)
        }

        let dotRect = CGRect(x: center.x - dotR, y: center.y - dotR, width: dotR * 2, height: dotR * 2)
        // Show Black swatch clearly in Dark Mode with subtle light rim so it never blends into dark cards.
        let fillColor = Theme.rgb(swatch.rgb).withAlphaComponent(alpha)
        ctx.setFillColor(fillColor.cgColor)
        ctx.fillEllipse(in: dotRect)

        let rimAlpha: CGFloat = (Theme.dark && swatch.rgb <= 0x222222) ? 0.55 : 0.16
        let rimColor = (Theme.dark ? NSColor.white : NSColor.black).withAlphaComponent(rimAlpha * alpha)
        ctx.setStrokeColor(rimColor.cgColor)
        ctx.setLineWidth(0.75)
        ctx.strokeEllipse(in: dotRect)
    }
}

/// Compact rounded tool card docked above the sidebar's `⋯` footer (Astra 2026-12-28 design).
/// Reading Mode = 80 pt; Edit Mode (Pages) = 138 pt; Edit Mode (Text) = 156 pt.
@MainActor final class PanelView: FlippedView {
    private(set) var buttons: [String: NSButton] = [:]
    var onTextFormatAction: ((String, String, UInt32) -> Void)?

    private let card = FlippedView()
    private let segmentTrack = FlippedView()
    private let textFormatBar = TextFormatBarView()
    private let hSep = NSView()
    private let vSep = NSView()
    private let readVSep = NSView()
    private let guidanceLabel = TextLine()
    private let scopeLabel = TextLine()
    private var model: PanelModel?
    private var isEditCard = false
    private var hasTextFormat = false

    private var leadingReadingBtn: SidebarPanelButton?
    private var trailingReadingBtn: SidebarPanelButton?
    private var doneBtn: SidebarPanelButton?
    private var segmentBtns: [SidebarPanelButton] = []
    private var actionBtns: [SidebarPanelButton] = []
    private var rotateBtns: [SidebarPanelButton] = []
    private var utilityToggleBtn: SidebarPanelButton?
    private var guidanceSection: PanelSection?
    private var rotationSection: PanelSection?
    private var lastCompact: Bool?

    private static let readingHeight: CGFloat = 80
    private static let editingPagesHeight: CGFloat = 138
    private static let editingTextHeight: CGFloat = 156

    func updateTextFormat(_ format: TextFormatModel?) {
        textFormatBar.onAction = onTextFormatAction
        textFormatBar.update(format)
    }

    func show(_ model: PanelModel, target: AnyObject, action: Selector, width: CGFloat) -> CGFloat {
        self.model = model
        subviews.forEach { $0.removeFromSuperview() }
        card.subviews.forEach { $0.removeFromSuperview() }
        segmentTrack.subviews.forEach { $0.removeFromSuperview() }
        buttons = [:]
        leadingReadingBtn = nil
        trailingReadingBtn = nil
        doneBtn = nil
        segmentBtns = []
        actionBtns = []
        rotateBtns = []
        utilityToggleBtn = nil
        guidanceSection = nil
        rotationSection = nil
        lastCompact = nil

        card.wantsLayer = true
        card.layer?.cornerRadius = 10
        card.layer?.backgroundColor = Theme.panelCard.cg
        card.layer?.borderColor = Theme.panelBorder.cg
        card.layer?.borderWidth = 0.5
        addSubview(card)

        hSep.wantsLayer = true
        hSep.layer?.backgroundColor = Theme.panelBorder.ns.withAlphaComponent(0.75).cgColor
        vSep.wantsLayer = true
        vSep.layer?.backgroundColor = Theme.panelBorder.ns.withAlphaComponent(0.75).cgColor
        readVSep.wantsLayer = true
        readVSep.layer?.backgroundColor = Theme.panelBorder.ns.withAlphaComponent(0.75).cgColor

        segmentTrack.wantsLayer = true
        segmentTrack.layer?.cornerRadius = 7
        segmentTrack.layer?.backgroundColor = Theme.segmentTrack.cg

        isEditCard = model.sections.contains { $0.style == "primary" || $0.style == "segments" }
        hasTextFormat = model.sections.contains { $0.style == "text_format" }

        for section in model.sections {
            switch section.style {
            case "leading_action":
                if let item = section.items.first {
                    let btn = SidebarPanelButton(item: item, look: .readingAction(accentIcon: false), target: target, action: action)
                    leadingReadingBtn = btn
                    buttons[item.id] = btn
                    card.addSubview(btn)
                }
            case "trailing_action":
                if let item = section.items.first {
                    let btn = SidebarPanelButton(item: item, look: .readingAction(accentIcon: true), target: target, action: action)
                    trailingReadingBtn = btn
                    buttons[item.id] = btn
                    card.addSubview(btn)
                }
            case "primary":
                if let item = section.items.first {
                    let btn = SidebarPanelButton(item: item, look: .primaryCapsule, target: target, action: action)
                    doneBtn = btn
                    buttons[item.id] = btn
                    card.addSubview(btn)
                }
            case "segments":
                card.addSubview(segmentTrack)
                for item in section.items {
                    let btn = SidebarPanelButton(item: item, look: .segment, target: target, action: action)
                    segmentBtns.append(btn)
                    buttons[item.id] = btn
                    segmentTrack.addSubview(btn)
                }
                if !section.title.isEmpty {
                    guidanceSection = section
                    guidanceLabel.set(section.title, font: .systemFont(ofSize: 11), color: Theme.textQuiet.ns, alignment: .center)
                    card.addSubview(guidanceLabel)
                }
            case "action_strip":
                for item in section.items {
                    let btn = SidebarPanelButton(item: item, look: .actionCell, target: target, action: action)
                    actionBtns.append(btn)
                    buttons[item.id] = btn
                    card.addSubview(btn)
                }
            case "text_format":
                textFormatBar.onAction = onTextFormatAction
                card.addSubview(textFormatBar)
            case "rotation":
                if !section.title.isEmpty {
                    rotationSection = section
                    scopeLabel.set(section.title, font: .systemFont(ofSize: 11.5), color: Theme.textQuiet.ns, alignment: .left)
                    card.addSubview(scopeLabel)
                }
                for item in section.items {
                    let btn = SidebarPanelButton(item: item, look: .utilityIcon, target: target, action: action)
                    rotateBtns.append(btn)
                    buttons[item.id] = btn
                    card.addSubview(btn)
                }
            case "utility_toggle":
                if let item = section.items.first {
                    let btn = SidebarPanelButton(item: item, look: .utilityIcon, target: target, action: action)
                    utilityToggleBtn = btn
                    buttons[item.id] = btn
                    card.addSubview(btn)
                }
            default:
                for item in section.items {
                    let btn = SidebarPanelButton(item: item, look: .actionCell, target: target, action: action)
                    actionBtns.append(btn)
                    buttons[item.id] = btn
                    card.addSubview(btn)
                }
            }
        }

        card.addSubview(hSep)
        if !isEditCard && leadingReadingBtn != nil && trailingReadingBtn != nil {
            card.addSubview(readVSep)
        }
        if isEditCard && utilityToggleBtn != nil {
            card.addSubview(vSep)
        }

        let totalHeight = !isEditCard ? Self.readingHeight : (hasTextFormat ? Self.editingTextHeight : Self.editingPagesHeight)
        layoutForWidth(width, height: totalHeight)
        return totalHeight
    }

    override func layout() {
        super.layout()
        if model != nil, bounds.width > 0 {
            layoutForWidth(bounds.width, height: bounds.height)
        }
    }

    private func layoutForWidth(_ width: CGFloat, height: CGFloat) {
        let isCompact = model.map { width < CGFloat($0.compactWidth) } ?? false
        if lastCompact != isCompact {
            lastCompact = isCompact
            for btn in buttons.values {
                (btn as? SidebarPanelButton)?.setCompact(isCompact)
            }
            if let gs = guidanceSection {
                let text = (isCompact && !gs.compactTitle.isEmpty) ? gs.compactTitle : gs.title
                guidanceLabel.set(text, font: .systemFont(ofSize: 11), color: Theme.textQuiet.ns, alignment: .center)
            }
            if let rs = rotationSection {
                let text = (isCompact && !rs.compactTitle.isEmpty) ? rs.compactTitle : rs.title
                scopeLabel.set(text, font: .systemFont(ofSize: 11.5), color: Theme.textQuiet.ns, alignment: .left)
            }
        }
        let marginX: CGFloat = 8
        let topClear: CGFloat = 4
        let bottomClear: CGFloat = 2
        let cardW = max(width - marginX * 2, 160)
        let cardH = max(height - topClear - bottomClear, 40)
        card.frame = NSRect(x: marginX, y: topClear, width: cardW, height: cardH)

        let padX: CGFloat = 6
        let innerW = max(cardW - padX * 2, 120)

        if !isEditCard {
            // Reading Mode (80 pt total -> 74 pt card):
            // 8 top + 28 primary row + 6 sep + 26 utility row + 6 bottom = 74 pt.
            let rowY: CGFloat = 8
            let rowH: CGFloat = 28
            let gap: CGFloat = 7
            let half = floor((innerW - gap) / 2)
            leadingReadingBtn?.frame = NSRect(x: padX, y: rowY, width: half, height: rowH)
            readVSep.frame = NSRect(x: padX + half + floor(gap / 2), y: rowY + 5, width: 1, height: rowH - 10)
            trailingReadingBtn?.frame = NSRect(x: padX + half + gap, y: rowY, width: innerW - half - gap, height: rowH)

            let sepY = rowY + rowH + 3
            hSep.frame = NSRect(x: padX + 2, y: sepY, width: innerW - 4, height: 0.5)

            layoutUtilityRow(y: sepY + 3, padX: padX, innerW: innerW)
        } else {
            // Edit Mode (138 pt total -> 132 pt card):
            // 8 top + 26 header + 20 context + 40 action strip + 6 sep + 26 utility + 6 bottom = 132 pt.
            let headerY: CGFloat = 8
            let headerH: CGFloat = 26
            let doneW: CGFloat = 54
            let headerGap: CGFloat = 8
            let segW = max(innerW - doneW - headerGap, 84)
            segmentTrack.frame = NSRect(x: padX, y: headerY, width: segW, height: headerH)
            let segCount = max(segmentBtns.count, 1)
            let segInset: CGFloat = 2
            let eachSeg = (segW - segInset * 2) / CGFloat(segCount)
            for (i, btn) in segmentBtns.enumerated() {
                btn.frame = NSRect(x: segInset + CGFloat(i) * eachSeg, y: segInset, width: eachSeg, height: headerH - segInset * 2)
            }
            doneBtn?.frame = NSRect(x: padX + segW + headerGap, y: headerY, width: doneW, height: headerH)

            let guideY = headerY + headerH + 3
            guidanceLabel.frame = NSRect(x: padX + 2, y: guideY, width: innerW - 4, height: 15)

            let stripY = headerY + headerH + 20
            let stripH: CGFloat = hasTextFormat ? 58 : 40
            if hasTextFormat {
                textFormatBar.frame = NSRect(x: padX, y: stripY, width: innerW, height: stripH)
            } else {
                let cellCount = max(actionBtns.count, 1)
                let cellGap: CGFloat = 4
                let cellW = (innerW - cellGap * CGFloat(cellCount - 1)) / CGFloat(cellCount)
                for (i, btn) in actionBtns.enumerated() {
                    btn.frame = NSRect(x: padX + CGFloat(i) * (cellW + cellGap), y: stripY, width: cellW, height: stripH)
                }
            }

            let sepY = stripY + stripH + 3
            hSep.frame = NSRect(x: padX + 2, y: sepY, width: innerW - 4, height: 0.5)

            layoutUtilityRow(y: sepY + 3, padX: padX, innerW: innerW)
        }
    }

    private func layoutUtilityRow(y: CGFloat, padX: CGFloat, innerW: CGFloat) {
        let rowH: CGFloat = 26
        let btnSize: CGFloat = 26
        let narrow = innerW < 190
        let divPad: CGFloat = narrow ? 4 : 6
        var rightEdge = padX + innerW

        if let toggle = utilityToggleBtn {
            rightEdge -= btnSize
            toggle.frame = NSRect(x: rightEdge, y: y, width: btnSize, height: rowH)
            rightEdge -= divPad + 1
            vSep.frame = NSRect(x: rightEdge, y: y + 5, width: 1, height: rowH - 10)
            rightEdge -= divPad
        }

        for btn in rotateBtns.reversed() {
            rightEdge -= btnSize
            btn.frame = NSRect(x: rightEdge, y: y, width: btnSize, height: rowH)
            rightEdge -= 2
        }

        let labelW = max(rightEdge - padX - 6, 40)
        let labelH: CGFloat = 15
        scopeLabel.frame = NSRect(x: padX + 4, y: y + floor((rowH - labelH) / 2), width: labelW, height: labelH)
    }
}
