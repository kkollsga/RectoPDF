import AppKit

/// Compact active-colour pill button for the Edit Text bar (owner, 2026-12-28).
/// Shows the active text colour cleanly; clicking opens an in-window 4×4 modern rainbow selector card
/// whose swatches and active selection state come strictly from Rust's `TextFormatModel`.
@MainActor final class ActiveColorButton: NSButton {
    var onPick: ((String, UInt32) -> Void)?

    private var activeRgb: UInt32?
    private var activeHex: String = ""
    private var swatches: [TextColorSwatch] = []
    private var enabledFlag = false
    private var hovered = false
    private var tracking: NSTrackingArea?
    private var card: ColorPaletteCard?
    private var outsideMonitor: Any?

    override init(frame: NSRect) {
        super.init(frame: frame)
        isBordered = false
        title = ""
        wantsLayer = true
        layer?.cornerRadius = 6
        layer?.borderWidth = 0.5
        target = self
        action = #selector(togglePopover)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func update(rgb: UInt32?, hex: String, swatches: [TextColorSwatch], enabled: Bool) {
        activeRgb = rgb
        activeHex = hex
        self.swatches = swatches
        enabledFlag = enabled
        isEnabled = enabled
        let name = swatches.first(where: { $0.selected })?.label ?? hex
        toolTip = "Text color: \(name)"
        setAccessibilityLabel("Text color: \(name)")
        if !enabled {
            closePopover()
        } else if let openCard = card {
            openCard.update(swatches: swatches, activeHex: hex)
        }
        applyAppearance()
    }

    func applyAppearance() {
        let activeOpen = (card != nil)
        layer?.backgroundColor = activeOpen
            ? Theme.accent.ns.withAlphaComponent(Theme.dark ? 0.24 : 0.14).cgColor
            : (hovered && enabledFlag ? Theme.rowActive.cg : Theme.segmentTrack.cg)
        layer?.borderColor = activeOpen
            ? Theme.accent.ns.withAlphaComponent(0.75).cgColor
            : Theme.panelBorder.ns.withAlphaComponent(Theme.dark ? 0.55 : 0.75).cgColor
        card?.applyAppearance()
        needsDisplay = true
    }

    func closePopover() {
        if let monitor = outsideMonitor {
            NSEvent.removeMonitor(monitor)
            outsideMonitor = nil
        }
        card?.removeFromSuperview()
        card = nil
        applyAppearance()
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        super.viewWillMove(toWindow: newWindow)
        if newWindow == nil {
            closePopover()
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: bounds, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) {
        guard enabledFlag else { return }
        hovered = true
        applyAppearance()
    }

    override func mouseExited(with event: NSEvent) {
        hovered = false
        applyAppearance()
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext, let activeRgb else { return }
        let alpha: CGFloat = enabledFlag ? 1.0 : 0.42
        let center = CGPoint(x: bounds.midX, y: bounds.midY)
        let dotR: CGFloat = 6.8
        let dotRect = CGRect(x: center.x - dotR, y: center.y - dotR, width: dotR * 2, height: dotR * 2)

        ctx.setFillColor(Theme.rgb(activeRgb).withAlphaComponent(alpha).cgColor)
        ctx.fillEllipse(in: dotRect)

        // Contrast rim so Ink stays legible in Dark Mode and White stays legible in Light Mode.
        let lum = relativeLuminance(activeRgb)
        let rimColor: NSColor
        if Theme.dark && lum < 0.15 {
            rimColor = NSColor.white.withAlphaComponent(0.55 * alpha)
        } else if !Theme.dark && lum > 0.85 {
            rimColor = NSColor.black.withAlphaComponent(0.32 * alpha)
        } else {
            rimColor = (Theme.dark ? NSColor.white : NSColor.black).withAlphaComponent(0.18 * alpha)
        }
        ctx.setStrokeColor(rimColor.cgColor)
        ctx.setLineWidth(0.9)
        ctx.strokeEllipse(in: dotRect)
    }

    @objc func togglePopover() {
        guard enabledFlag, !swatches.isEmpty else { return }
        if card != nil {
            closePopover()
            return
        }
        guard let host = window?.contentView else { return }
        let picker = ColorPaletteCard(
            swatches: swatches,
            activeHex: activeHex
        ) { [weak self] hex, rgb in
            self?.closePopover()
            self?.onPick?(hex, rgb)
        }
        let sz = picker.preferredSize
        let anchor = convert(bounds, to: host)
        // Float cleanly above the active color button, aligned to its right edge and clamped inside the window.
        let x = min(max(anchor.maxX - sz.width, 8), max(host.bounds.width - sz.width - 8, 8))
        let y: CGFloat
        if host.isFlipped {
            y = max(anchor.minY - sz.height - 8, 8)
        } else {
            y = min(anchor.maxY + 8, max(host.bounds.height - sz.height - 8, 8))
        }
        picker.frame = NSRect(origin: NSPoint(x: round(x), y: round(y)), size: sz)
        host.addSubview(picker)
        card = picker

        // Dismiss on any click outside the floating card or on Escape, without stealing text-editor focus.
        outsideMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .keyDown]) { [weak self] event in
            guard let self, let openCard = self.card else { return event }
            if event.type == .keyDown {
                if event.keyCode == 53 { // Escape
                    self.closePopover()
                    return nil
                }
                return event
            }
            guard event.window === self.window else {
                self.closePopover()
                return event
            }
            let ptInCard = openCard.convert(event.locationInWindow, from: nil)
            let ptInBtn = self.convert(event.locationInWindow, from: nil)
            if !openCard.bounds.contains(ptInCard) && !self.bounds.contains(ptInBtn) {
                self.closePopover()
            }
            return event
        }
        applyAppearance()
    }
}

/// Floating 4×4 modern rainbow colour selector card anchored above `ActiveColorButton`.
@MainActor private final class ColorPaletteCard: FlippedView {
    private var swatches: [TextColorSwatch]
    private var activeHex: String
    private let onPick: (String, UInt32) -> Void
    private let captionLabel = TextLine()
    private let gridView = FlippedView()
    private var swatchButtons: [PopoverSwatchButton] = []
    private var defaultCaption = ""

    private static let cols = 4
    private static let cellSide: CGFloat = 28
    private static let cellGap: CGFloat = 6
    private static let padX: CGFloat = 12
    private static let padTop: CGFloat = 12
    private static let padBottom: CGFloat = 10
    private static let captionGap: CGFloat = 8
    private static let captionH: CGFloat = 15

    var preferredSize: NSSize {
        let rows = max((swatches.count + Self.cols - 1) / Self.cols, 1)
        let gridW = CGFloat(Self.cols) * Self.cellSide + CGFloat(Self.cols - 1) * Self.cellGap
        let gridH = CGFloat(rows) * Self.cellSide + CGFloat(rows - 1) * Self.cellGap
        return NSSize(
            width: gridW + Self.padX * 2,
            height: Self.padTop + gridH + Self.captionGap + Self.captionH + Self.padBottom
        )
    }

    init(swatches: [TextColorSwatch], activeHex: String, onPick: @escaping (String, UInt32) -> Void) {
        self.swatches = swatches
        self.activeHex = activeHex
        self.onPick = onPick
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 12
        layer?.borderWidth = 0.75
        shadow = NSShadow()
        layer?.shadowOpacity = 0.22
        layer?.shadowRadius = 14
        layer?.shadowOffset = CGSize(width: 0, height: -4)

        addSubview(gridView)
        addSubview(captionLabel)
        rebuild()
        applyAppearance()
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func update(swatches: [TextColorSwatch], activeHex: String) {
        self.swatches = swatches
        self.activeHex = activeHex
        rebuild()
        applyAppearance()
    }

    func applyAppearance() {
        layer?.backgroundColor = Theme.panelCard.cg
        layer?.borderColor = Theme.panelBorder.ns.withAlphaComponent(Theme.dark ? 0.9 : 0.85).cgColor
        layer?.shadowColor = NSColor.black.withAlphaComponent(Theme.dark ? 0.55 : 0.22).cgColor
        setCaption(defaultCaption)
        for btn in swatchButtons {
            btn.needsDisplay = true
        }
    }

    private func rebuild() {
        swatchButtons.forEach { $0.removeFromSuperview() }
        swatchButtons = []

        let rows = max((swatches.count + Self.cols - 1) / Self.cols, 1)
        let gridW = CGFloat(Self.cols) * Self.cellSide + CGFloat(Self.cols - 1) * Self.cellGap
        let gridH = CGFloat(rows) * Self.cellSide + CGFloat(rows - 1) * Self.cellGap
        gridView.frame = NSRect(x: Self.padX, y: Self.padTop, width: gridW, height: gridH)

        if let sel = swatches.first(where: { $0.selected }) {
            defaultCaption = "\(sel.label)  \(sel.hex)"
        } else {
            defaultCaption = activeHex
        }

        for (i, swatch) in swatches.enumerated() {
            let r = i / Self.cols
            let c = i % Self.cols
            let cell = PopoverSwatchButton(
                swatch: swatch,
                onHover: { [weak self] hovered in
                    guard let self else { return }
                    let text = hovered.map { "\($0.label)  \($0.hex)" } ?? self.defaultCaption
                    self.setCaption(text)
                },
                onPick: onPick
            )
            cell.frame = NSRect(
                x: CGFloat(c) * (Self.cellSide + Self.cellGap),
                y: CGFloat(r) * (Self.cellSide + Self.cellGap),
                width: Self.cellSide,
                height: Self.cellSide
            )
            gridView.addSubview(cell)
            swatchButtons.append(cell)
        }

        captionLabel.frame = NSRect(
            x: Self.padX,
            y: Self.padTop + gridH + Self.captionGap,
            width: gridW,
            height: Self.captionH
        )
        setCaption(defaultCaption)
    }

    private func setCaption(_ text: String) {
        captionLabel.set(text, font: .monospacedDigitSystemFont(ofSize: 10.5, weight: .medium), color: Theme.textQuiet.ns, alignment: .center)
    }
}

/// Crisp circular colour swatch inside the 4×4 rainbow card with hover ring and high-contrast checkmark.
@MainActor private final class PopoverSwatchButton: NSButton {
    private let swatch: TextColorSwatch
    private let onHover: (TextColorSwatch?) -> Void
    private let onPick: (String, UInt32) -> Void
    private var hovered = false
    private var tracking: NSTrackingArea?

    init(swatch: TextColorSwatch, onHover: @escaping (TextColorSwatch?) -> Void, onPick: @escaping (String, UInt32) -> Void) {
        self.swatch = swatch
        self.onHover = onHover
        self.onPick = onPick
        super.init(frame: .zero)
        isBordered = false
        title = ""
        wantsLayer = true
        toolTip = "\(swatch.label) (\(swatch.hex))"
        setAccessibilityLabel(swatch.label)
        setAccessibilityValue(swatch.selected ? 1 : 0)
        target = self
        action = #selector(clicked)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: bounds, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) {
        hovered = true
        onHover(swatch)
        needsDisplay = true
    }

    override func mouseExited(with event: NSEvent) {
        hovered = false
        onHover(nil)
        needsDisplay = true
    }

    @objc private func clicked() {
        onPick(swatch.hex, swatch.rgb)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        let center = CGPoint(x: bounds.midX, y: bounds.midY)
        let dotR: CGFloat = hovered ? 10.2 : 9.5

        if swatch.selected || hovered {
            let ringR = dotR + 2.6
            let ringRect = CGRect(x: center.x - ringR, y: center.y - ringR, width: ringR * 2, height: ringR * 2)
            let ringColor = swatch.selected ? Theme.accent.ns : Theme.textQuiet.ns.withAlphaComponent(0.55)
            ctx.setStrokeColor(ringColor.cgColor)
            ctx.setLineWidth(swatch.selected ? 1.8 : 1.1)
            ctx.strokeEllipse(in: ringRect)
        }

        let dotRect = CGRect(x: center.x - dotR, y: center.y - dotR, width: dotR * 2, height: dotR * 2)
        ctx.setFillColor(Theme.rgb(swatch.rgb).cgColor)
        ctx.fillEllipse(in: dotRect)

        let lum = relativeLuminance(swatch.rgb)
        let rimColor: NSColor
        if Theme.dark && lum < 0.15 {
            rimColor = NSColor.white.withAlphaComponent(0.52)
        } else if !Theme.dark && lum > 0.85 {
            rimColor = NSColor.black.withAlphaComponent(0.28)
        } else {
            rimColor = (Theme.dark ? NSColor.white : NSColor.black).withAlphaComponent(0.14)
        }
        ctx.setStrokeColor(rimColor.cgColor)
        ctx.setLineWidth(0.8)
        ctx.strokeEllipse(in: dotRect)

        if swatch.selected {
            let checkColor: NSColor = lum > 0.62 ? NSColor(calibratedWhite: 0.12, alpha: 0.92) : NSColor.white
            ctx.setStrokeColor(checkColor.cgColor)
            ctx.setLineWidth(1.8)
            ctx.setLineCap(.round)
            ctx.setLineJoin(.round)
            ctx.beginPath()
            // NSButton is flipped (+y downward), so dip down to +2.7 then sweep up to -2.5.
            ctx.move(to: CGPoint(x: center.x - 3.6, y: center.y + 0.1))
            ctx.addLine(to: CGPoint(x: center.x - 1.1, y: center.y + 2.7))
            ctx.addLine(to: CGPoint(x: center.x + 3.9, y: center.y - 2.5))
            ctx.strokePath()
        }
    }
}

private func relativeLuminance(_ rgb: UInt32) -> CGFloat {
    let r = CGFloat((rgb >> 16) & 0xFF) / 255.0
    let g = CGFloat((rgb >> 8) & 0xFF) / 255.0
    let b = CGFloat(rgb & 0xFF) / 255.0
    return 0.2126 * r + 0.7152 * g + 0.0722 * b
}
