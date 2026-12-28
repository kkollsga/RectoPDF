import AppKit
import QuartzCore

/// Modern, hover-responsive button used inside the compact sidebar tool card (`PanelView`).
/// Zero policy or wording lives here — Rust supplies `title`, `symbol`, `help`, `selected`, `enabled`, and `destructive`.
@MainActor final class SidebarPanelButton: NSButton {
    enum Look {
        case readingAction(accentIcon: Bool)
        case closeIcon
        case segment
        case actionCell
        case sizePill
        case utilityIcon
    }

    private let item: PanelItem
    private let look: Look
    private var compact = false
    private var hovered = false
    private var pressed = false
    private var tracking: NSTrackingArea?
    /// Dedicated fixed-size icon box + caption subviews for `.actionCell` so every icon is centered
    /// horizontally & vertically in an identical bounding field with a consistent small margin above its text.
    private let cellIconView: NSImageView?
    private let cellCaptionView: TextLine?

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
        if case .actionCell = look {
            let iv = NSImageView()
            iv.imageAlignment = .alignCenter
            iv.imageScaling = .scaleProportionallyDown
            self.cellIconView = iv
            self.cellCaptionView = TextLine()
        } else {
            self.cellIconView = nil
            self.cellCaptionView = nil
        }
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
        if let iv = cellIconView, let lbl = cellCaptionView {
            addSubview(iv)
            addSubview(lbl)
        }
        if case .segment = look {
            self.setAccessibilityRole(.radioButton)
            self.setAccessibilityValue(item.selected ? 1 : 0)
        } else if case .utilityIcon = look {
            self.setAccessibilityValue(item.selected ? 1 : 0)
        } else if case .sizePill = look {
            self.setAccessibilityValue(item.selected ? 1 : 0)
        } else if case .actionCell = look {
            self.setAccessibilityValue(item.selected ? 1 : 0)
        }
        applyLook()
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        super.hitTest(point) != nil ? self : nil
    }

    override func layout() {
        super.layout()
        if case .actionCell = look, let iv = cellIconView, let lbl = cellCaptionView {
            let iconBoxW: CGFloat = 24
            let iconBoxH: CGFloat = 20
            let iconY: CGFloat = 5
            let captionMargin: CGFloat = 3
            iv.frame = NSRect(x: floor((bounds.width - iconBoxW) / 2), y: iconY, width: iconBoxW, height: iconBoxH)
            lbl.frame = NSRect(x: 2, y: iconY + iconBoxH + captionMargin, width: max(bounds.width - 4, 16), height: 11)
        }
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
        case .closeIcon:
            layer?.cornerRadius = 11
            if pressed {
                layer?.backgroundColor = Theme.rowActive.ns.cgColor
            } else if hovered {
                layer?.backgroundColor = Theme.rowActive.ns.withAlphaComponent(0.75).cgColor
            } else {
                layer?.backgroundColor = Theme.segmentTrack.ns.withAlphaComponent(Theme.dark ? 0.55 : 0.65).cgColor
            }
            if let img = symbolImage(pointSize: 10.5, weight: .semibold) {
                image = img
                imagePosition = .imageOnly
                contentTintColor = hovered ? Theme.textStrong.ns : Theme.textQuiet.ns
                title = ""
            } else {
                image = nil
                imagePosition = .noImage
                attributedTitle = NSAttributedString(string: "×", attributes: [
                    .font: NSFont.systemFont(ofSize: 13, weight: .semibold),
                    .foregroundColor: hovered ? Theme.textStrong.ns : Theme.textQuiet.ns,
                ])
            }

        case .segment:
            layer?.cornerRadius = 6
            if item.selected {
                layer?.backgroundColor = Theme.segmentSelected.cg
                layer?.borderColor = Theme.panelBorder.ns.withAlphaComponent(Theme.dark ? 0.55 : 0.70).cgColor
                layer?.borderWidth = 0.5
            } else if hovered && item.enabled {
                layer?.backgroundColor = Theme.rowActive.ns.withAlphaComponent(0.55).cgColor
                layer?.borderWidth = 0
            } else {
                layer?.backgroundColor = nil
                layer?.borderWidth = 0
            }
            if let img = symbolImage(pointSize: 13.5, weight: item.selected ? .semibold : .regular) {
                image = img
                imagePosition = .imageOnly
                contentTintColor = item.selected ? (item.enabled ? Theme.accent.ns : quietColor) : (hovered && item.enabled ? Theme.textStrong.ns : quietColor)
                title = ""
            } else {
                image = nil
                imagePosition = .noImage
                let fg = item.selected ? (item.enabled ? Theme.textStrong.ns : quietColor) : quietColor
                attributedTitle = NSAttributedString(string: shownTitle, attributes: [
                    .font: NSFont.systemFont(ofSize: 12, weight: item.selected ? .semibold : .medium),
                    .foregroundColor: fg,
                ])
            }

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
            layer?.cornerRadius = 7
            if pressed {
                layer?.backgroundColor = (destructiveActive ? Theme.destructive.ns.withAlphaComponent(0.14) : Theme.rowActive.ns).cgColor
            } else if item.selected && item.enabled {
                layer?.backgroundColor = Theme.accent.ns.withAlphaComponent(Theme.dark ? 0.24 : 0.14).cgColor
            } else if hovered {
                layer?.backgroundColor = (destructiveActive ? Theme.destructive.ns.withAlphaComponent(0.09) : Theme.rowActive.ns.withAlphaComponent(0.65)).cgColor
            } else {
                layer?.backgroundColor = nil
            }
            let iconFg = destructiveActive
                ? Theme.destructive.ns
                : (item.selected && item.enabled ? Theme.accent.ns : (hovered && item.enabled ? Theme.textStrong.ns : bodyColor))
            let labelFg = destructiveActive
                ? Theme.destructive.ns
                : (item.selected && item.enabled ? Theme.accent.ns : (hovered && item.enabled ? Theme.textBody.ns : quietColor))
            image = nil
            imagePosition = .noImage
            title = ""
            if let iv = cellIconView, let lbl = cellCaptionView {
                iv.image = symbolImage(pointSize: 15.0, weight: item.selected ? .medium : .regular)
                iv.contentTintColor = iconFg
                lbl.set(
                    shownTitle,
                    font: .systemFont(ofSize: 9.0, weight: item.selected ? .semibold : .medium),
                    color: labelFg,
                    alignment: .center
                )
            }

        case .sizePill:
            layer?.cornerRadius = 6
            if pressed {
                layer?.backgroundColor = Theme.rowActive.ns.cgColor
                layer?.borderWidth = 0.5
                layer?.borderColor = Theme.panelBorder.ns.withAlphaComponent(0.65).cgColor
            } else if item.selected && item.enabled {
                layer?.backgroundColor = Theme.accent.ns.withAlphaComponent(Theme.dark ? 0.26 : 0.15).cgColor
                layer?.borderWidth = 0.5
                layer?.borderColor = Theme.accent.ns.withAlphaComponent(Theme.dark ? 0.55 : 0.40).cgColor
            } else if hovered && item.enabled {
                layer?.backgroundColor = Theme.rowActive.ns.withAlphaComponent(0.75).cgColor
                layer?.borderWidth = 0.5
                layer?.borderColor = Theme.panelBorder.ns.withAlphaComponent(0.55).cgColor
            } else {
                layer?.backgroundColor = Theme.segmentTrack.ns.withAlphaComponent(Theme.dark ? 0.55 : 0.70).cgColor
                layer?.borderWidth = 0.5
                layer?.borderColor = Theme.panelBorder.ns.withAlphaComponent(Theme.dark ? 0.40 : 0.55).cgColor
            }
            let fg = (item.selected && item.enabled) ? Theme.accent.ns : (hovered && item.enabled ? Theme.textStrong.ns : bodyColor)
            if let img = symbolImage(pointSize: 11.0, weight: item.selected ? .semibold : .regular) {
                image = img
                imagePosition = .imageLeading
                contentTintColor = fg
                attributedTitle = NSAttributedString(string: " " + shownTitle, attributes: [
                    .font: NSFont.systemFont(ofSize: 10.5, weight: item.selected ? .semibold : .medium),
                    .foregroundColor: fg,
                ])
            } else {
                image = nil
                imagePosition = .noImage
                attributedTitle = NSAttributedString(string: shownTitle, attributes: [
                    .font: NSFont.systemFont(ofSize: 11.0, weight: item.selected ? .semibold : .medium),
                    .foregroundColor: fg,
                ])
            }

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

/// Clean, compact single-row Text formatting strip docked inside the Edit Mode card when the Text tool is active
/// (owner, 2026-12-28): embedded-only Font menu with "Add Font to PDF…" submenu, compact size pill, and
/// active colour button opening a 4×4 modern rainbow popover. Zero font lists or policy live here — everything
/// comes from Rust's `TextFormatModel`.
@MainActor final class TextFormatBarView: FlippedView {
    var onAction: ((String, String, UInt32) -> Void)?

    private let fontButton = NSButton(title: "", target: nil, action: nil)
    private let sizePill = FlippedView()
    private let sizeDownBtn = NSButton(title: "", target: nil, action: nil)
    private let sizeLabel = TextLine()
    private let sizeUpBtn = NSButton(title: "", target: nil, action: nil)
    private let colorButton = ActiveColorButton(frame: .zero)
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

        colorButton.onPick = { [weak self] hex, rgb in
            self?.onAction?("set_color", hex, rgb)
        }
        addSubview(colorButton)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func update(_ next: TextFormatModel?) {
        format = next
        applyAppearance()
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

        colorButton.update(
            rgb: format?.colorRgb,
            hex: format?.colorHex ?? "",
            swatches: format?.swatches ?? [],
            enabled: enabled
        )
    }

    override func layout() {
        super.layout()
        let w = bounds.width
        guard w > 40 else { return }
        let rowH: CGFloat = 28
        let y = floor((bounds.height - rowH) / 2)
        let colGap: CGFloat = 5
        let colorW: CGFloat = 28
        let pillW: CGFloat = w < 195 ? 68 : 78
        let fontW = max(w - pillW - colorW - colGap * 2, 56)

        fontButton.frame = NSRect(x: 0, y: y, width: fontW, height: rowH)
        sizePill.frame = NSRect(x: fontW + colGap, y: y, width: pillW, height: rowH)
        let stepW: CGFloat = w < 195 ? 19 : 21
        sizeDownBtn.frame = NSRect(x: 1, y: 1, width: stepW, height: rowH - 2)
        sizeUpBtn.frame = NSRect(x: pillW - stepW - 1, y: 1, width: stepW, height: rowH - 2)
        let lblW = max(pillW - stepW * 2 - 2, 24)
        sizeLabel.frame = NSRect(x: stepW + 1, y: floor((rowH - 14) / 2), width: lblW, height: 14)

        colorButton.frame = NSRect(x: fontW + colGap + pillW + colGap, y: y, width: colorW, height: rowH)
    }

    func toggleColorPopover() {
        colorButton.togglePopover()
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

/// Compact rounded tool card docked flush at the bottom of the sidebar while `⋯` is hidden (owner, 2026-12-28).
/// Upper-left `×` closes the card/Edit Mode; Edit Mode header uses a 4-icon tools strip (Pages, Text, Crop, Insert).
@MainActor final class PanelView: FlippedView {
    private(set) var buttons: [String: NSButton] = [:]
    var onTextFormatAction: ((String, String, UInt32) -> Void)?

    private let card = FlippedView()
    private let segmentTrack = FlippedView()
    private let textFormatBar = TextFormatBarView()
    private let headerSep = NSView()
    private let hSep = NSView()
    private let vSep = NSView()
    private let readVSep = NSView()
    private let headerTitleLabel = TextLine()
    private let guidanceLabel = TextLine()
    private let scopeLabel = TextLine()
    private var model: PanelModel?
    private var isEditCard = false
    private var hasTextFormat = false

    private var leadingReadingBtn: SidebarPanelButton?
    private var trailingReadingBtn: SidebarPanelButton?
    private var closeBtn: SidebarPanelButton?
    private var segmentBtns: [SidebarPanelButton] = []
    private var actionBtns: [SidebarPanelButton] = []
    private var secondaryBtns: [SidebarPanelButton] = []
    private var rotateBtns: [SidebarPanelButton] = []
    private var utilityToggleBtn: SidebarPanelButton?
    private var guidanceSection: PanelSection?
    private var rotationSection: PanelSection?
    private var lastCompact: Bool?

    private static let readingHeight: CGFloat = 104
    private static let editingPagesHeight: CGFloat = 144
    private static let editingWithSecondaryHeight: CGFloat = 172
    private static let editingTextHeight: CGFloat = 134

    func updateTextFormat(_ format: TextFormatModel?) {
        textFormatBar.onAction = onTextFormatAction
        textFormatBar.update(format)
    }

    func toggleColorPopover() {
        textFormatBar.toggleColorPopover()
    }

    func show(_ model: PanelModel, target: AnyObject, action: Selector, width: CGFloat) -> CGFloat {
        self.model = model
        subviews.forEach { $0.removeFromSuperview() }
        card.subviews.forEach { $0.removeFromSuperview() }
        segmentTrack.subviews.forEach { $0.removeFromSuperview() }
        buttons = [:]
        leadingReadingBtn = nil
        trailingReadingBtn = nil
        closeBtn = nil
        segmentBtns = []
        actionBtns = []
        secondaryBtns = []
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

        headerSep.wantsLayer = true
        headerSep.layer?.backgroundColor = Theme.panelBorder.ns.withAlphaComponent(0.75).cgColor
        hSep.wantsLayer = true
        hSep.layer?.backgroundColor = Theme.panelBorder.ns.withAlphaComponent(0.75).cgColor
        vSep.wantsLayer = true
        vSep.layer?.backgroundColor = Theme.panelBorder.ns.withAlphaComponent(0.75).cgColor
        readVSep.wantsLayer = true
        readVSep.layer?.backgroundColor = Theme.panelBorder.ns.withAlphaComponent(0.75).cgColor

        segmentTrack.wantsLayer = true
        segmentTrack.layer?.cornerRadius = 7
        segmentTrack.layer?.backgroundColor = Theme.segmentTrack.cg

        isEditCard = model.sections.contains { $0.style == "segments" }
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
                    let btn = SidebarPanelButton(item: item, look: .closeIcon, target: target, action: action)
                    closeBtn = btn
                    buttons[item.id] = btn
                    card.addSubview(btn)
                }
                if !isEditCard && !section.title.isEmpty {
                    headerTitleLabel.set(section.title, font: .systemFont(ofSize: 12, weight: .semibold), color: Theme.textStrong.ns, alignment: .left)
                    card.addSubview(headerTitleLabel)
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
            case "secondary_strip":
                for item in section.items {
                    let btn = SidebarPanelButton(item: item, look: .sizePill, target: target, action: action)
                    secondaryBtns.append(btn)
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

        card.addSubview(headerSep)
        card.addSubview(hSep)
        if !isEditCard && leadingReadingBtn != nil && trailingReadingBtn != nil {
            card.addSubview(readVSep)
        }
        if isEditCard && utilityToggleBtn != nil {
            card.addSubview(vSep)
        }

        let totalHeight = !isEditCard
            ? Self.readingHeight
            : (hasTextFormat ? Self.editingTextHeight : (secondaryBtns.isEmpty ? Self.editingPagesHeight : Self.editingWithSecondaryHeight))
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
        let bottomClear: CGFloat = 8
        let cardW = max(width - marginX * 2, 160)
        let cardH = max(height - topClear - bottomClear, 40)
        card.frame = NSRect(x: marginX, y: topClear, width: cardW, height: cardH)

        let padX: CGFloat = 7
        let innerW = max(cardW - padX * 2, 120)

        if !isEditCard {
            // Reading Mode (104 pt total -> 92 pt card, flush at bottom with `⋯` hidden):
            // 6 top + 22 header (× + Tools) + 5 sep + 28 primary row + 5 sep + 26 utility row = 92 pt.
            let headerY: CGFloat = 6
            let closeSize: CGFloat = 22
            closeBtn?.frame = NSRect(x: padX, y: headerY, width: closeSize, height: closeSize)
            headerTitleLabel.frame = NSRect(x: padX + closeSize + 8, y: headerY + 3, width: max(innerW - closeSize - 10, 40), height: 16)

            let hSepY = headerY + closeSize + 4
            headerSep.frame = NSRect(x: padX + 2, y: hSepY, width: innerW - 4, height: 0.5)

            let rowY = hSepY + 3
            let rowH: CGFloat = 28
            let gap: CGFloat = 7
            let half = floor((innerW - gap) / 2)
            leadingReadingBtn?.frame = NSRect(x: padX, y: rowY, width: half, height: rowH)
            readVSep.frame = NSRect(x: padX + half + floor(gap / 2), y: rowY + 5, width: 1, height: rowH - 10)
            trailingReadingBtn?.frame = NSRect(x: padX + half + gap, y: rowY, width: innerW - half - gap, height: rowH)

            let sepY = rowY + rowH + 3
            hSep.frame = NSRect(x: padX + 2, y: sepY, width: innerW - 4, height: 0.5)

            layoutUtilityRow(y: sepY + 2, padX: padX, innerW: innerW)
        } else {
            // Edit Mode (flush at bottom with `⋯` hidden):
            // Upper-left `×` close button + 4-icon tools header row (Pages, Text, Crop, Insert).
            let headerY: CGFloat = 7
            let headerH: CGFloat = 26
            let closeSize: CGFloat = 24
            closeBtn?.frame = NSRect(x: padX, y: headerY + 1, width: closeSize, height: closeSize)
            let divX = padX + closeSize + 6
            headerSep.frame = NSRect(x: divX, y: headerY + 5, width: 1, height: headerH - 10)
            let segX = divX + 7
            let segW = max(padX + innerW - segX, 96)
            segmentTrack.frame = NSRect(x: segX, y: headerY, width: segW, height: headerH)
            let segCount = max(segmentBtns.count, 1)
            let segInset: CGFloat = 2
            let eachSeg = (segW - segInset * 2) / CGFloat(segCount)
            for (i, btn) in segmentBtns.enumerated() {
                btn.frame = NSRect(x: segInset + CGFloat(i) * eachSeg, y: segInset, width: eachSeg, height: headerH - segInset * 2)
            }

            let guideY = headerY + headerH + 4
            guidanceLabel.frame = NSRect(x: padX + 2, y: guideY, width: innerW - 4, height: 15)

            let stripY = headerY + headerH + 21
            let stripH: CGFloat = hasTextFormat ? 32 : (secondaryBtns.isEmpty ? 42 : 70)
            if hasTextFormat {
                textFormatBar.frame = NSRect(x: padX, y: stripY, width: innerW, height: stripH)
            } else {
                let cellCount = max(actionBtns.count, 1)
                let cellGap: CGFloat = 3
                let cellW = (innerW - cellGap * CGFloat(cellCount - 1)) / CGFloat(cellCount)
                for (i, btn) in actionBtns.enumerated() {
                    btn.frame = NSRect(x: padX + CGFloat(i) * (cellW + cellGap), y: stripY, width: cellW, height: 42)
                }
                if !secondaryBtns.isEmpty {
                    let secY = stripY + 45
                    let secCount = secondaryBtns.count
                    let secGap: CGFloat = 4
                    let secW = (innerW - secGap * CGFloat(secCount - 1)) / CGFloat(secCount)
                    for (i, btn) in secondaryBtns.enumerated() {
                        btn.frame = NSRect(x: padX + CGFloat(i) * (secW + secGap), y: secY, width: secW, height: 24)
                    }
                }
            }

            let sepY = stripY + stripH + 4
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

/// Compact clickable unsaved-changes marker on a sidebar tab row (owner, 2026-12-28):
/// draws a crisp 7 pt dot at rest and reveals a subtle hover pill + save glyph on direct pointer hover.
final class TabSaveMarkerButton: NSButton {
    var onSave: (() -> Void)?
    private let dot = CALayer()
    private let icon = NSImageView()
    private var pointerOver = false
    private var tracking: NSTrackingArea?

    override var isFlipped: Bool { true }

    override init(frame: NSRect) {
        super.init(frame: frame)
        isBordered = false
        title = ""
        focusRingType = .none
        wantsLayer = true
        layer?.cornerRadius = 5
        dot.actions = ["position": NSNull(), "bounds": NSNull(), "hidden": NSNull(), "backgroundColor": NSNull()]
        dot.cornerRadius = 3.5
        layer?.addSublayer(dot)
        let cfg = NSImage.SymbolConfiguration(pointSize: 11.5, weight: .semibold)
        icon.image = NSImage(systemSymbolName: "square.and.arrow.down", accessibilityDescription: nil)?.withSymbolConfiguration(cfg)
        icon.imageScaling = .scaleProportionallyDown
        icon.isHidden = true
        addSubview(icon)
        target = self
        action = #selector(clicked)
        applyLook()
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override var isHidden: Bool {
        didSet {
            if isHidden && pointerOver {
                pointerOver = false
                applyLook()
            }
        }
    }

    func configure(tooltip: String) {
        toolTip = tooltip
        setAccessibilityLabel(tooltip)
        applyLook()
    }

    func applyLook() {
        dot.backgroundColor = Theme.accent.cg
        dot.isHidden = pointerOver
        icon.isHidden = !pointerOver
        icon.contentTintColor = Theme.accent.ns
        layer?.backgroundColor = pointerOver ? Theme.accent.ns.withAlphaComponent(0.16).cgColor : nil
    }

    override func layout() {
        super.layout()
        dot.frame = NSRect(x: floor((bounds.width - 7) / 2), y: floor((bounds.height - 7) / 2), width: 7, height: 7)
        icon.frame = NSRect(x: floor((bounds.width - 14) / 2), y: floor((bounds.height - 14) / 2), width: 14, height: 14)
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: bounds, options: [.mouseEnteredAndExited, .cursorUpdate, .activeInActiveApp, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) {
        pointerOver = true
        applyLook()
    }

    override func mouseExited(with event: NSEvent) {
        pointerOver = false
        applyLook()
    }

    override func cursorUpdate(with event: NSEvent) {
        NSCursor.pointingHand.set()
    }

    @objc private func clicked() {
        onSave?()
    }
}

/// A shortened name in full, over its own row, as Finder and Mail do: past the sidebar's edge if it needs to, gone as the pointer leaves. It takes no clicks, and moves nothing.
final class RevealLabel: FlippedView {
    let label = TextLine()

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.cornerRadius = 5
        layer?.borderWidth = 0.5
        addSubview(label)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func show(_ text: String, font: NSFont, color: NSColor, over place: NSRect, room: CGFloat) {
        layer?.backgroundColor = Theme.pill.cg
        layer?.borderColor = Theme.hairline.cg
        // In the row's own colour (owner, 2026-11-07: "the expanded name should have the color of the title").
        label.set(text, font: font, color: color, wraps: true)
        let padding: CGFloat = 4
        let width = room - place.minX - padding * 2
        let size = label.size(width: max(width, 40))
        label.frame = NSRect(x: padding, y: 2, width: size.width + 1, height: size.height)
        frame = NSRect(x: place.minX - padding, y: place.minY - 2, width: size.width + 1 + padding * 2, height: size.height + 4)
        isHidden = false
    }
}
