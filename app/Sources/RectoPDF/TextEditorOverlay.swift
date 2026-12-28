import AppKit
import CoreText
import QuartzCore

/// One font entry from Rust's embedded-only PDF font list or "Add Font to PDF…" submenu.
struct TextFontOption: Decodable, Equatable {
    let id: String
    let label: String
    let inPdf: Bool

    enum CodingKeys: String, CodingKey {
        case id, label
        case inPdf = "in_pdf"
    }
}

/// One colour swatch decided by Rust for the Text Tool sidebar menu.
struct TextColorSwatch: Decodable, Equatable {
    let rgb: UInt32
    let hex: String
    let label: String
    let selected: Bool
}

/// Complete Rust-decided formatting state for the Text Tool sidebar card.
struct TextFormatModel: Decodable, Equatable {
    let enabled: Bool
    let hasDraft: Bool
    let selectedFont: String
    let selectedFontLabel: String
    let fontSize: Float
    let sizeLabel: String
    let canShrink: Bool
    let canGrow: Bool
    let colorRgb: UInt32
    let colorHex: String
    let availableFonts: [TextFontOption]
    let addableFonts: [TextFontOption]
    let swatches: [TextColorSwatch]
    let fontMenuLabel: String
    let addFontLabel: String
    let sizeDownHelp: String
    let sizeUpHelp: String
    let addBoxLabel: String
    let placeBoxMode: Bool

    enum CodingKeys: String, CodingKey {
        case enabled, swatches
        case hasDraft = "has_draft"
        case selectedFont = "selected_font"
        case selectedFontLabel = "selected_font_label"
        case fontSize = "font_size"
        case sizeLabel = "size_label"
        case canShrink = "can_shrink"
        case canGrow = "can_grow"
        case colorRgb = "color_rgb"
        case colorHex = "color_hex"
        case availableFonts = "available_fonts"
        case addableFonts = "addable_fonts"
        case fontMenuLabel = "font_menu_label"
        case addFontLabel = "add_font_label"
        case sizeDownHelp = "size_down_help"
        case sizeUpHelp = "size_up_help"
        case addBoxLabel = "add_box_label"
        case placeBoxMode = "place_box_mode"
    }
}

/// Decoded Rust overlay payload from `textEditorOverlayJson(core:)` — zero policy or wording lives in Swift (AGENTS.md Rule 2).
struct TextEditorOverlayModel: Decodable {
    let version: UInt64
    let editMode: Bool
    let editTool: String
    let active: Bool
    let acceptsPointer: Bool
    let maxBitmapBytes: UInt64
    let tabId: UInt32
    let page: UInt32
    let loading: Bool
    let blocks: [TextOverlayBlock]
    let draft: TextOverlayDraft?
    let committedOverlays: [TextCommittedOverlay]
    let format: TextFormatModel?
    let crop: CropOverlayModel?
    let pageGrid: Bool
    let placeBoxMode: Bool
    let dialog: String?

    enum CodingKeys: String, CodingKey {
        case version, crop, dialog
        case editMode = "edit_mode"
        case editTool = "edit_tool"
        case active
        case acceptsPointer = "accepts_pointer"
        case maxBitmapBytes = "max_bitmap_bytes"
        case tabId = "tab_id"
        case page
        case loading
        case blocks
        case draft
        case committedOverlays = "committed_overlays"
        case format
        case pageGrid = "page_grid"
        case placeBoxMode = "place_box_mode"
    }
}

struct TextOverlayBlock: Decodable {
    let id: String
    let kind: String
    let editable: Bool
    let hovered: Bool
    let active: Bool
    let rect: [Float]
}

struct TextOverlayGlyphRun: Decodable {
    let fontKey: String
    let text: String
    let xOffsets: [Float]
    let fallback: Bool

    enum CodingKeys: String, CodingKey {
        case text, fallback
        case fontKey = "font_key"
        case xOffsets = "x_offsets"
    }
}

struct TextOverlayLine: Decodable {
    let text: String
    let x: Float
    let y: Float
    let baselineY: Float
    let baselineOrigin: [Float]
    let advanceDir: [Float]
    let upDir: [Float]
    let width: Float
    let height: Float
    let fallback: Bool
    let runs: [TextOverlayGlyphRun]

    enum CodingKeys: String, CodingKey {
        case text, x, y, width, height, fallback, runs
        case baselineY = "baseline_y"
        case baselineOrigin = "baseline_origin"
        case advanceDir = "advance_dir"
        case upDir = "up_dir"
    }
}

struct TextOverlayDraft: Decodable {
    let blockId: String
    let rect: [Float]
    let maskRect: [Float]
    let paperRgb: UInt32
    let nativeTurns: UInt8
    let fontSize: Float
    let horizScale: Float
    let colorRgb: UInt32
    let lines: [TextOverlayLine]
    let selectionRects: [[Float]]
    let markedRects: [[Float]]
    let caretRect: [Float]?
    let text: String
    let selUtf16: [UInt32]
    let markedUtf16: [UInt32]?
    let dirty: Bool
    let overflow: Bool
    let overflowBanner: String?
    let overflowBannerRect: [Float]?
    let maskNeeded: Bool
    let canCommit: Bool
    let copyRestricted: Bool

    enum CodingKeys: String, CodingKey {
        case rect, lines, text, dirty, overflow
        case blockId = "block_id"
        case maskRect = "mask_rect"
        case paperRgb = "paper_rgb"
        case nativeTurns = "native_turns"
        case fontSize = "font_size"
        case horizScale = "horiz_scale"
        case colorRgb = "color_rgb"
        case selectionRects = "selection_rects"
        case markedRects = "marked_rects"
        case caretRect = "caret_rect"
        case selUtf16 = "sel_utf16"
        case markedUtf16 = "marked_utf16"
        case overflowBanner = "overflow_banner"
        case overflowBannerRect = "overflow_banner_rect"
        case maskNeeded = "mask_needed"
        case canCommit = "can_commit"
        case copyRestricted = "copy_restricted"
    }
}

struct TextCommittedOverlay: Decodable {
    let page: UInt32
    let blockId: String
    let rect: [Float]
    let maskRect: [Float]
    let paperRgb: UInt32
    let nativeTurns: UInt8
    let fontSize: Float
    let horizScale: Float
    let colorRgb: UInt32
    let lines: [TextOverlayLine]

    enum CodingKeys: String, CodingKey {
        case page, rect, lines
        case blockId = "block_id"
        case maskRect = "mask_rect"
        case paperRgb = "paper_rgb"
        case nativeTurns = "native_turns"
        case fontSize = "font_size"
        case horizScale = "horiz_scale"
        case colorRgb = "color_rgb"
    }
}

/// Bounded cache of `CGFont`s loaded directly from Rust-supplied embedded PDF bytes or bundled `Tuffy.ttf`.
/// Never falls back to arbitrary installed system fonts (docs/design/edit-mode.md §3, Astra M4 Blocking #4).
@MainActor final class TextEditorFontVault {
    private var cgFonts: [String: CGFont] = [:]
    private var order: [String] = []
    private static let maxFonts = 16

    func clear() {
        cgFonts.removeAll()
        order.removeAll()
    }

    func ctFont(core: AppCore, fontKey: String, size: CGFloat) -> CTFont {
        let ptSize = max(size, 0.5)
        if fontKey.hasPrefix("base14:") {
            let psName = String(fontKey.dropFirst("base14:".count))
            return CTFontCreateWithName(psName as CFString, ptSize, nil)
        }
        if let cg = loadCGFont(core: core, fontKey: fontKey) {
            return CTFontCreateWithGraphicsFont(cg, ptSize, nil, nil)
        }
        if fontKey != "tuffy", let tuffy = loadCGFont(core: core, fontKey: "tuffy") {
            return CTFontCreateWithGraphicsFont(tuffy, ptSize, nil, nil)
        }
        return CTFontCreateWithName("Helvetica" as CFString, ptSize, nil)
    }

    private func loadCGFont(core: AppCore, fontKey: String) -> CGFont? {
        if let existing = cgFonts[fontKey] { return existing }
        guard let bytes = textEditorFontBytes(core: core, fontKey: fontKey), !bytes.isEmpty else { return nil }
        let data = Data(bytes) as CFData
        guard let provider = CGDataProvider(data: data), let font = CGFont(provider) else { return nil }
        if cgFonts.count >= Self.maxFonts, let oldest = order.first {
            order.removeFirst()
            cgFonts.removeValue(forKey: oldest)
        }
        cgFonts[fontKey] = font
        order.append(fontKey)
        return font
    }
}

/// CoreGraphics layer that paints Rust's exact block outlines, Rust-shaped & positioned glyph runs
/// (with exact native rotations, embedded/bundled fonts, and artwork-only backdrop when ready),
/// selection, IME underlines, caret, Rust-placed overflow banner, and protected-tab committed overlays.
/// Strictly bounded to the visible viewport intersection and hard-capped at `maxBitmapBytes` (8 MiB).
final class TextEditorCanvasLayer: CALayer {
    var blocks: [TextOverlayBlock] = []
    var draft: TextOverlayDraft?
    var committed: [TextCommittedOverlay] = []
    var crop: CropOverlayModel?
    var liveCropRect: CGRect?
    var livePlaceRect: CGRect?
    var resolvedFonts: [String: CTFont] = [:]
    var originOffset: CGPoint = .zero
    var invScale: CGFloat = 1.0
    var accentColor: CGColor = NSColor(srgbRed: 0.0, green: 0.48, blue: 1.0, alpha: 1.0).cgColor

    override init() {
        super.init()
        anchorPoint = .zero
        zPosition = 8
        isOpaque = false
        needsDisplayOnBoundsChange = true
    }

    override init(layer: Any) {
        super.init(layer: layer)
        if let other = layer as? TextEditorCanvasLayer {
            blocks = other.blocks
            draft = other.draft
            committed = other.committed
            crop = other.crop
            liveCropRect = other.liveCropRect
            livePlaceRect = other.livePlaceRect
            resolvedFonts = other.resolvedFonts
            originOffset = other.originOffset
            invScale = other.invScale
            accentColor = other.accentColor
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    static func cgRect(_ r: [Float]) -> CGRect {
        guard r.count == 4 else { return .zero }
        return CGRect(x: CGFloat(r[0]), y: CGFloat(r[1]), width: CGFloat(r[2]), height: CGFloat(r[3]))
    }

    override func draw(in ctx: CGContext) {
        ctx.saveGState()
        // Translate into page-shown coordinates (layer is clipped to visible overlay rect for <= 8 MiB bitmap cap).
        ctx.translateBy(x: -originOffset.x, y: -originOffset.y)

        // 1. Committed in-memory overlays (ONLY populated for protected tabs so zero plaintext touches disk).
        // Skip the block currently open as an active draft so shortening an expanded edit never exposes stale glyphs (R3 #8).
        for ov in committed where ov.blockId != draft?.blockId {
            drawPaperMask(ctx: ctx, maskRect: Self.cgRect(ov.maskRect), paperRgb: ov.paperRgb)
            drawLines(ctx: ctx, fontSize: CGFloat(ov.fontSize), horizScale: ov.horizScale, colorRgb: ov.colorRgb, lines: ov.lines)
        }

        let accent = accentColor

        // 2. Owner (2026-12-28): zero markers on inactive text — show a clean dotted field outline ONLY on hover.
        for blk in blocks where !blk.active && blk.hovered && blk.editable {
            let rect = Self.cgRect(blk.rect).insetBy(dx: -2.5, dy: -1.5)
            guard rect.width > 0, rect.height > 0 else { continue }
            let path = CGPath(roundedRect: rect, cornerWidth: 3 * invScale, cornerHeight: 3 * invScale, transform: nil)
            ctx.addPath(path)
            ctx.setFillColor(accent.copy(alpha: 0.05) ?? accent)
            ctx.fillPath()
            ctx.addPath(path)
            ctx.setStrokeColor(accent.copy(alpha: 0.82) ?? accent)
            ctx.setLineWidth(1.0 * invScale)
            ctx.setLineCap(.round)
            ctx.setLineDash(phase: 0, lengths: [2.5 * invScale, 2.5 * invScale])
            ctx.strokePath()
            ctx.setLineDash(phase: 0, lengths: [])
        }

        // 3. Active live draft: artwork-only backdrop (zero mask when ready!) + Rust-shaped glyphs + selection + caret + overflow banner.
        if let draft {
            if draft.maskNeeded {
                drawPaperMask(ctx: ctx, maskRect: Self.cgRect(draft.maskRect), paperRgb: draft.paperRgb)
            }

            // Selection highlights.
            let selColor = (NSColor.selectedTextBackgroundColor.usingColorSpace(.sRGB) ?? .systemBlue)
                .withAlphaComponent(0.35)
                .cgColor
            ctx.setFillColor(selColor)
            for sr in draft.selectionRects {
                ctx.fill(Self.cgRect(sr))
            }

            // Rust-positioned glyph runs (exact font, exact native rotation, exact Tz horizontal scaling & scalar X offsets).
            drawLines(ctx: ctx, fontSize: CGFloat(draft.fontSize), horizScale: draft.horizScale, colorRgb: draft.colorRgb, lines: draft.lines)

            // IME marked text underlines.
            ctx.setFillColor(accent)
            for mr in draft.markedRects {
                ctx.fill(Self.cgRect(mr))
            }

            // Active block border (minimal rounded accent blue when fitting, crisp red when overflowing).
            let boxRect = Self.cgRect(draft.rect).insetBy(dx: -3, dy: -2)
            let boxPath = CGPath(roundedRect: boxRect, cornerWidth: 3.5 * invScale, cornerHeight: 3.5 * invScale, transform: nil)
            let borderColor = draft.overflow
                ? (NSColor.systemRed.usingColorSpace(.sRGB) ?? .systemRed).cgColor
                : accent
            if draft.overflow {
                ctx.addPath(boxPath)
                ctx.setFillColor(borderColor.copy(alpha: 0.07) ?? borderColor)
                ctx.fillPath()
            }
            ctx.addPath(boxPath)
            ctx.setStrokeColor(borderColor)
            ctx.setLineWidth(1.25 * invScale)
            ctx.strokePath()

            // Caret bar.
            if let caret = draft.caretRect {
                var cr = Self.cgRect(caret)
                cr.size.width = max(cr.size.width, 1.5 * invScale)
                ctx.setFillColor(borderColor)
                ctx.fill(cr)
            }

            // Overflow banner pill at Rust's exact computed rect and wording.
            if draft.overflow, let banner = draft.overflowBanner, !banner.isEmpty, let br = draft.overflowBannerRect {
                drawOverflowBanner(ctx: ctx, text: banner, rect: Self.cgRect(br), redColor: borderColor)
            }
        }

        // 4. M5 `+ Text Box` live placement rubber-band rectangle.
        if let placeRect = livePlaceRect, placeRect.width >= 4, placeRect.height >= 4 {
            let p = CGPath(roundedRect: placeRect, cornerWidth: 3 * invScale, cornerHeight: 3 * invScale, transform: nil)
            ctx.addPath(p)
            ctx.setFillColor(accent.copy(alpha: 0.08) ?? accent)
            ctx.fillPath()
            ctx.addPath(p)
            ctx.setStrokeColor(accent)
            ctx.setLineWidth(1.25 * invScale)
            ctx.setLineDash(phase: 0, lengths: [4 * invScale, 3 * invScale])
            ctx.strokePath()
            ctx.setLineDash(phase: 0, lengths: [])
        }

        ctx.restoreGState()
    }

    private func drawPaperMask(ctx: CGContext, maskRect: CGRect, paperRgb: UInt32) {
        let mask = maskRect.insetBy(dx: -1.5, dy: -1.0)
        ctx.setFillColor(Theme.rgb(paperRgb).cgColor)
        ctx.fill(mask)
    }

    private func drawLines(ctx: CGContext, fontSize: CGFloat, horizScale: Float, colorRgb: UInt32, lines: [TextOverlayLine]) {
        let textColor = Theme.rgb(colorRgb).cgColor
        // Apply PDF horizontal scaling (`Tz` %) along advanceDir so live rendering matches Save (Astra M4 Round 2 B6).
        let tz = CGFloat(max(horizScale, 1.0) / 100.0)
        for line in lines {
            guard line.baselineOrigin.count == 2, line.advanceDir.count == 2, line.upDir.count == 2 else { continue }
            let ox = CGFloat(line.baselineOrigin[0])
            let oy = CGFloat(line.baselineOrigin[1])
            let advX = CGFloat(line.advanceDir[0])
            let advY = CGFloat(line.advanceDir[1])
            let upX = CGFloat(line.upDir[0])
            let upY = CGFloat(line.upDir[1])

            for run in line.runs {
                let cacheKey = "\(run.fontKey)|\(fontSize)"
                let ctFont = resolvedFonts[cacheKey]
                    ?? resolvedFonts["tuffy|\(fontSize)"]
                    ?? CTFontCreateWithName("Helvetica" as CFString, max(fontSize, 0.5), nil)
                let attrs: [NSAttributedString.Key: Any] = [
                    NSAttributedString.Key(kCTFontAttributeName as String): ctFont,
                    NSAttributedString.Key(kCTForegroundColorAttributeName as String): textColor,
                ]
                var idx = 0
                // Iterate Unicode scalars to stay 1:1 with Rust's `text.chars()` glyph offset array (Astra M4 Round 2 B6).
                for scalar in run.text.unicodeScalars {
                    let xOff = idx < run.xOffsets.count ? CGFloat(run.xOffsets[idx]) : 0
                    idx += 1
                    let px = ox + advX * xOff
                    let py = oy + advY * xOff
                    let astr = NSAttributedString(string: String(scalar), attributes: attrs)
                    let ctLine = CTLineCreateWithAttributedString(astr)
                    ctx.saveGState()
                    // Exact 2x3 text matrix aligning glyph +x to Rust's advanceDir * (Tz/100) and glyph +y to Rust's upDir.
                    ctx.textMatrix = CGAffineTransform(a: advX * tz, b: advY * tz, c: upX, d: upY, tx: px, ty: py)
                    CTLineDraw(ctLine, ctx)
                    ctx.restoreGState()
                }
            }
        }
    }

    private func drawOverflowBanner(ctx: CGContext, text: String, rect: CGRect, redColor: CGColor) {
        let font = CTFontCreateWithName("Helvetica-Bold" as CFString, 10.0, nil)
        let attrs: [NSAttributedString.Key: Any] = [
            NSAttributedString.Key(kCTFontAttributeName as String): font,
            NSAttributedString.Key(kCTForegroundColorAttributeName as String): NSColor.white.cgColor,
        ]
        let ctLine = CTLineCreateWithAttributedString(NSAttributedString(string: text, attributes: attrs))
        let lineBounds = CTLineGetBoundsWithOptions(ctLine, [])
        let pillW = max(rect.width, lineBounds.width + 16)
        let pillH = max(rect.height, 20)
        let pill = CGRect(x: rect.minX, y: rect.minY, width: pillW, height: pillH)

        let path = CGPath(roundedRect: pill, cornerWidth: 5, cornerHeight: 5, transform: nil)
        ctx.addPath(path)
        ctx.setFillColor(redColor.copy(alpha: 0.94) ?? redColor)
        ctx.fillPath()

        ctx.saveGState()
        let tx = pill.minX + 8
        let ty = pill.minY + (pillH + lineBounds.height) * 0.5 - 2.0
        ctx.textMatrix = CGAffineTransform(a: 1, b: 0, c: 0, d: -1, tx: tx, ty: ty)
        CTLineDraw(ctLine, ctx)
        ctx.restoreGState()
    }
}

/// Invisible `NSTextInputClient` first-responder host forwarding keyboard, IME composition (with explicit
/// replacementRange for reconversion), and standard Edit menu selectors straight into Rust `UiAction::TextEdit`.
@MainActor final class TextEditorInputView: NSView, NSTextInputClient {
    private let core: AppCore
    var onSync: (() -> Void)?
    var currentDraft: (() -> TextOverlayDraft?)?
    var caretScreenRect: (() -> NSRect)?

    init(core: AppCore) {
        self.core = core
        super.init(frame: .zero)
        isHidden = true
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { true }

    private func send(_ op: String, text: String = "", x: Double = -1, y: Double = -1, flags: UInt32 = 0) {
        _ = core.act(action: .textEdit(op: op, text: text, x: x, y: y, flags: flags))
        if let copied = textEditorTakeClipboard(core: core) {
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setString(copied, forType: .string)
        }
        onSync?()
    }

    private static func encodeImePayload(text: String, replacementRange: NSRange, selectedRange: NSRange) -> String {
        let rl: Int64 = replacementRange.location == NSNotFound ? -1 : Int64(replacementRange.location)
        let rn: Int64 = replacementRange.location == NSNotFound ? -1 : Int64(replacementRange.length)
        let sl: Int = selectedRange.location == NSNotFound ? 0 : selectedRange.location
        let sn: Int = selectedRange.location == NSNotFound ? 0 : selectedRange.length
        let obj: [String: Any] = ["t": text, "rl": rl, "rn": rn, "sl": sl, "sn": sn]
        guard let data = try? JSONSerialization.data(withJSONObject: obj),
              let json = String(data: data, encoding: .utf8)
        else { return text }
        return "\u{1E}" + json
    }

    private func modifierFlags(_ event: NSEvent) -> UInt32 {
        var f: UInt32 = 0
        if event.modifierFlags.contains(.shift) { f |= 1 << 0 }
        if event.modifierFlags.contains(.command) { f |= 1 << 1 }
        if event.modifierFlags.contains(.option) { f |= 1 << 2 }
        return f
    }

    override func keyDown(with event: NSEvent) {
        // When an IME composition is active, let macOS input methods handle Return/arrows/deletion/Escape
        // natively so candidate confirmation & navigation are never intercepted (Astra M4 Round 3 #10).
        if hasMarkedText() {
            interpretKeyEvents([event])
            return
        }
        let mods = modifierFlags(event)
        let cmd = (mods & (1 << 1)) != 0
        let chars = event.charactersIgnoringModifiers?.lowercased() ?? ""
        if cmd {
            switch chars {
            case "z":
                send("key", text: (mods & 1) != 0 ? "redo" : "undo", flags: mods)
                return
            case "a":
                send("key", text: "select_all", flags: mods)
                return
            case "c":
                send("key", text: "copy", flags: mods)
                return
            case "x":
                send("key", text: "cut", flags: mods)
                return
            case "v":
                paste(nil)
                return
            default:
                break
            }
            if event.keyCode == 36 || event.keyCode == 76 {
                send("key", text: "return", flags: mods)
                return
            }
            super.keyDown(with: event)
            return
        }

        switch event.keyCode {
        case 53: send("key", text: "escape", flags: mods); return
        case 36, 76: send("key", text: "return", flags: mods); return
        case 51: send("key", text: "backspace", flags: mods); return
        case 117: send("key", text: "delete", flags: mods); return
        case 123: send("key", text: "left", flags: mods); return
        case 124: send("key", text: "right", flags: mods); return
        case 126: send("key", text: "up", flags: mods); return
        case 125: send("key", text: "down", flags: mods); return
        case 115: send("key", text: "home", flags: mods); return
        case 119: send("key", text: "end", flags: mods); return
        default: break
        }
        interpretKeyEvents([event])
    }

    @objc func copy(_ sender: Any?) { send("key", text: "copy") }
    @objc func cut(_ sender: Any?) { send("key", text: "cut") }
    @objc func paste(_ sender: Any?) {
        if let str = NSPasteboard.general.string(forType: .string), !str.isEmpty {
            send("insert", text: str)
        }
    }
    override func selectAll(_ sender: Any?) { send("key", text: "select_all") }
    @objc func undo(_ sender: Any?) { send("key", text: "undo") }
    @objc func redo(_ sender: Any?) { send("key", text: "redo") }

    // MARK: NSTextInputClient

    nonisolated func insertText(_ string: Any, replacementRange: NSRange) {
        let str = (string as? NSAttributedString)?.string ?? (string as? String) ?? ""
        MainActor.assumeIsolated {
            let payload = Self.encodeImePayload(text: str, replacementRange: replacementRange, selectedRange: NSRange(location: 0, length: 0))
            // Use dedicated `ime_insert` op so literal clipboard pastes via `insert` can never forge IME ranges (Astra M4 R4 #5).
            self.send("ime_insert", text: payload)
        }
    }

    nonisolated override func doCommand(by selector: Selector) {
        MainActor.assumeIsolated {
            switch selector {
            case #selector(NSResponder.insertNewline(_:)): self.send("key", text: "return")
            case #selector(NSResponder.deleteBackward(_:)): self.send("key", text: "backspace")
            case #selector(NSResponder.deleteForward(_:)): self.send("key", text: "delete")
            case #selector(NSResponder.deleteWordBackward(_:)): self.send("key", text: "backspace", flags: 1 << 2)
            case #selector(NSResponder.cancelOperation(_:)): self.send("key", text: "escape")
            case #selector(NSResponder.moveLeft(_:)): self.send("key", text: "left")
            case #selector(NSResponder.moveRight(_:)): self.send("key", text: "right")
            case #selector(NSResponder.moveUp(_:)): self.send("key", text: "up")
            case #selector(NSResponder.moveDown(_:)): self.send("key", text: "down")
            case #selector(NSResponder.moveLeftAndModifySelection(_:)): self.send("key", text: "left", flags: 1 << 0)
            case #selector(NSResponder.moveRightAndModifySelection(_:)): self.send("key", text: "right", flags: 1 << 0)
            case #selector(NSResponder.moveUpAndModifySelection(_:)): self.send("key", text: "up", flags: 1 << 0)
            case #selector(NSResponder.moveDownAndModifySelection(_:)): self.send("key", text: "down", flags: 1 << 0)
            case #selector(NSResponder.selectAll(_:)): self.send("key", text: "select_all")
            default: break
            }
        }
    }

    nonisolated func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        let str = (string as? NSAttributedString)?.string ?? (string as? String) ?? ""
        MainActor.assumeIsolated {
            let payload = Self.encodeImePayload(text: str, replacementRange: replacementRange, selectedRange: selectedRange)
            self.send("marked", text: payload)
        }
    }

    nonisolated func unmarkText() {
        MainActor.assumeIsolated { self.send("unmark") }
    }

    nonisolated func selectedRange() -> NSRange {
        MainActor.assumeIsolated {
            guard let s = self.currentDraft?()?.selUtf16, s.count == 2 else { return NSRange(location: NSNotFound, length: 0) }
            return NSRange(location: Int(s[0]), length: Int(s[1]))
        }
    }

    nonisolated func markedRange() -> NSRange {
        MainActor.assumeIsolated {
            guard let m = self.currentDraft?()?.markedUtf16, m.count == 2 else { return NSRange(location: NSNotFound, length: 0) }
            return NSRange(location: Int(m[0]), length: Int(m[1]))
        }
    }

    nonisolated func hasMarkedText() -> Bool { MainActor.assumeIsolated { self.currentDraft?()?.markedUtf16 != nil } }

    nonisolated func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? {
        let sub: String? = MainActor.assumeIsolated {
            guard let text = self.currentDraft?()?.text else { return nil }
            let ns = text as NSString
            guard range.location != NSNotFound, range.location <= ns.length else { return nil }
            let clamped = NSRange(location: range.location, length: min(range.length, ns.length - range.location))
            actualRange?.pointee = clamped
            return ns.substring(with: clamped)
        }
        return sub.map { NSAttributedString(string: $0) }
    }

    nonisolated func validAttributesForMarkedText() -> [NSAttributedString.Key] { [] }

    nonisolated func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        MainActor.assumeIsolated {
            actualRange?.pointee = range
            return self.caretScreenRect?() ?? .zero
        }
    }

    nonisolated func characterIndex(for point: NSPoint) -> Int { 0 }
}

/// Coordinates Rust's `TextEditorOverlay` with `PageArea`'s page layers and `TextEditorInputView`.
@MainActor final class TextEditorOverlayController {
    private let core: AppCore
    private let fonts = TextEditorFontVault()
    let inputView: TextEditorInputView
    private(set) var model: TextEditorOverlayModel?
    private var layers: [UInt32: TextEditorCanvasLayer] = [:]
    private var cropLayer: CropLiveOverlayLayer?
    private var cropLayerPage: UInt32?
    private weak var lastDocLayer: CALayer?
    private var lastFrames: [UInt32: CGRect] = [:]
    private var lastVersion: UInt64 = 0
    private var lastDraftBlockId: String?
    private var lastTabId: UInt32 = 0
    private var lastPage: UInt32 = 0
    private var lastMag: CGFloat = 1.0
    private var lastBacking: CGFloat = 2.0

    /// Live GPU tile-translation hook wired by `PageArea` so shift drags move the actual rendered page tiles at 120 fps.
    var onLiveTileShift: ((UInt32, CGPoint?) -> Void)?
    /// Releases stale detached tile layers held underneath arriving replacement tiles during a crop hold (Astra Round 3 S1).
    var onReleaseCropHold: ((UInt32) -> Void)?

    // M5 interactive drag states (Crop handle/shift drag & `+ Text Box` placement drag).
    private enum CropDragMode {
        case handle(Int) // 0=TL, 1=T, 2=TR, 3=R, 4=BR, 5=B, 6=BL, 7=L
        case shift
    }
    private var cropDrag: (tabId: UInt32, page: UInt32, mode: CropDragMode, startPt: CGPoint, startRect: CGRect, currentRect: CGRect)?
    /// Holds the final live crop/shift visual state across mouse-up until replacement tiles for the matching
    /// preview generation arrive, with a scheduled expiry timer (Astra S1/S2).
    private var nextHoldId: UInt64 = 0
    private var pendingCropHold: (
        id: UInt64,
        tabId: UInt32,
        page: UInt32,
        prevPdfBox: [Float],
        prevOverrideGen: UInt64,
        prevBounds: CGRect,
        startMag: CGFloat,
        liveRect: CGRect,
        shiftDelta: CGPoint?,
        origContentRect: [Float]?,
        origRevealRect: [Float]?,
        origRevealImageId: UInt64,
        sawDetach: Bool,
        tileArrived: Bool,
        expiresAt: CFTimeInterval
    )?
    private var cropHoldTimer: Timer?
    private var cropSnapFeedback: CropSnapFeedback?
    /// Reveal image ID owned by THIS pane so non-reading comparison panes never clear the reading pane's reveal (Astra Round 2 S6).
    private var ownedRevealImageId: UInt64?
    private var placeDrag: (tabId: UInt32, page: UInt32, startPt: CGPoint, startDoc: NSPoint, currentRect: CGRect)?

    init(core: AppCore) {
        self.core = core
        self.inputView = TextEditorInputView(core: core)
        self.inputView.currentDraft = { [weak self] in self?.model?.draft }
        SharedThumbImageCache.shared.registerEvictionObserver(owner: self) { [weak self] evictedId in
            guard let self else { return }
            let wasOwned = self.ownedRevealImageId == evictedId
            if wasOwned { self.ownedRevealImageId = nil }
            if wasOwned || self.pendingCropHold?.origRevealImageId == evictedId {
                self.cropLayer?.clearRevealContents()
            }
        }
    }

    var isActive: Bool { model?.active == true }
    var isCropActive: Bool { model?.crop?.active == true && model?.acceptsPointer == true }
    var isPlaceBoxMode: Bool { model?.placeBoxMode == true && model?.acceptsPointer == true }
    var hasActiveCropHold: Bool { pendingCropHold != nil }
    var acceptsPointer: Bool { model?.acceptsPointer == true }
    var hasDraft: Bool { model?.draft != nil }
    var hasCommittedOverlays: Bool { !(model?.committedOverlays.isEmpty ?? true) }
    var isDraggingM5: Bool { cropDrag != nil || placeDrag != nil }

    /// Whether a pointer down at document-space `point` belongs to the text editor, `+ Text Box`, or Crop tool,
    /// allowing Snapshot tool and ordinary drag selection outside blocks to work unobstructed (Significant #7).
    func shouldInterceptPointer(atDocument point: NSPoint, pageLayers: [UInt32: CALayer], documentView: NSView) -> Bool {
        guard let m = model, m.acceptsPointer else { return false }
        if m.placeBoxMode || m.crop?.active == true { return true }
        if m.draft != nil { return true }
        guard let pageLayer = pageLayers[m.page], let docLayer = documentView.layer else { return false }
        let ptInPage = docLayer.convert(point, to: pageLayer)
        for blk in m.blocks {
            let r = TextEditorCanvasLayer.cgRect(blk.rect).insetBy(dx: -4, dy: -4)
            if r.contains(ptInPage) { return true }
        }
        return false
    }

    /// Starts an interactive Crop drag or `+ Text Box` placement drag if active; returns true if consumed.
    func beginM5Drag(atDocument point: NSPoint, pageLayers: [UInt32: CALayer], documentView: NSView) -> Bool {
        guard let m = model, m.acceptsPointer, let docLayer = documentView.layer else { return false }
        if m.placeBoxMode, let pageLayer = pageLayers[m.page] {
            let pt = docLayer.convert(point, to: pageLayer)
            let rect = CGRect(origin: pt, size: .zero)
            placeDrag = (m.tabId, m.page, pt, point, rect)
            return true
        }
        if let crop = m.crop, crop.active, let pageLayer = pageLayers[crop.page] {
            let pt = docLayer.convert(point, to: pageLayer)
            let base = TextEditorCanvasLayer.cgRect(crop.visibleRect)
            guard base.width > 1, base.height > 1 else { return false }
            if let idx = CropInteractions.hitTestHandle(point: pt, base: base, hitRadius: 14.0) {
                releaseCropHold(pageLayers: pageLayers, docLayer: docLayer)
                cropSnapFeedback = nil
                cropDrag = (crop.tabId, crop.page, .handle(idx), pt, base, base)
                refreshLiveCropLayer(page: crop.page, pageLayers: pageLayers, docLayer: docLayer)
                return true
            }
            if base.contains(pt) {
                releaseCropHold(pageLayers: pageLayers, docLayer: docLayer)
                cropSnapFeedback = nil
                cropDrag = (crop.tabId, crop.page, .shift, pt, base, base)
                refreshLiveCropLayer(page: crop.page, pageLayers: pageLayers, docLayer: docLayer)
                return true
            }
            return true
        }
        return false
    }

    private func cancelCropHoldTimer() {
        cropHoldTimer?.invalidate()
        cropHoldTimer = nil
    }

    private func releaseCropHold(pageLayers: [UInt32: CALayer]? = nil, docLayer: CALayer? = nil) {
        cancelCropHoldTimer()
        if let prev = pendingCropHold {
            pendingCropHold = nil
            onLiveTileShift?(prev.page, nil)
            onReleaseCropHold?(prev.page)
            if let pageLayers, let doc = docLayer ?? lastDocLayer {
                refreshLiveCropLayer(page: prev.page, pageLayers: pageLayers, docLayer: doc)
            }
        }
    }

    private func scheduleCropHoldExpiry(holdId: UInt64, page: UInt32) {
        cancelCropHoldTimer()
        let timer = Timer(timeInterval: 1.5, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, let hold = self.pendingCropHold, hold.id == holdId else { return }
                self.cropHoldTimer = nil
                // Re-sync with Rust rather than blindly dropping held pixels: `sync()` releases on expiry ONLY
                // when no replacement preview or tile render is still in flight (`ready && covered`), so slow
                // replacements keep held pixels until full visible-cell coverage completes (Astra Round 6 S1).
                self.inputView.onSync?()
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        cropHoldTimer = timer
    }

    func isHoldingCrop(page: UInt32) -> Bool {
        pendingCropHold?.page == page
    }

    func isReplacementReadyForHold(page: UInt32, pageLayers: [UInt32: CALayer]) -> Bool {
        guard let hold = pendingCropHold, hold.page == page, let crop = model?.crop, crop.previewReady else {
            return false
        }
        let genChanged = crop.overrideGen != hold.prevOverrideGen
        let boxChanged = crop.pdfVisibleBox != hold.prevPdfBox
        let boundsChanged = pageLayers[page].map { $0.bounds != hold.prevBounds } ?? false
        return genChanged || boundsChanged || (boxChanged && hold.prevOverrideGen == 0)
    }

    func cropCursor(atDocument point: NSPoint, pageLayers: [UInt32: CALayer], documentView: NSView) -> String {
        guard let crop = model?.crop, crop.active, let pageLayer = pageLayers[crop.page], let docLayer = documentView.layer else {
            return "crosshair"
        }
        let pt = docLayer.convert(point, to: pageLayer)
        let base = TextEditorCanvasLayer.cgRect(crop.visibleRect)
        let hitR: CGFloat = 14.0
        let handles: [CGPoint] = [
            CGPoint(x: base.minX, y: base.minY),
            CGPoint(x: base.midX, y: base.minY),
            CGPoint(x: base.maxX, y: base.minY),
            CGPoint(x: base.maxX, y: base.midY),
            CGPoint(x: base.maxX, y: base.maxY),
            CGPoint(x: base.midX, y: base.maxY),
            CGPoint(x: base.minX, y: base.maxY),
            CGPoint(x: base.minX, y: base.midY),
        ]
        if handles.contains(where: { hypot(pt.x - $0.x, pt.y - $0.y) <= hitR }) {
            return "crosshair"
        }
        if base.contains(pt) {
            return "openhand"
        }
        return "crosshair"
    }

    private func releaseOwnedReveal() {
        if let id = ownedRevealImageId {
            ownedRevealImageId = nil
            SharedThumbImageCache.shared.clearReveal(ifMatches: id)
        }
    }

    private func revealImage(for crop: CropOverlayModel) -> CGImage? {
        guard !crop.protectedTab, crop.revealImageId != 0 else {
            releaseOwnedReveal()
            return nil
        }
        if let cached = SharedThumbImageCache.shared.cachedRevealImage(id: crop.revealImageId) {
            ownedRevealImageId = crop.revealImageId
            return cached
        }
        guard let raw = textEditorFontBytes(core: core, fontKey: "crop_reveal:\(crop.revealImageId)"),
              let (img, bytes) = CropInteractions.decodeRevealImage(raw: raw) else {
            releaseOwnedReveal()
            return nil
        }
        ownedRevealImageId = crop.revealImageId
        return SharedThumbImageCache.shared.storeReveal(imageId: crop.revealImageId, image: img, bytes: bytes)
    }

    private func queryRustCropSnap(_ key: String) -> CropSnapResponse? {
        guard let raw = textEditorFontBytes(core: core, fontKey: key) else { return nil }
        return try? JSONDecoder().decode(CropSnapResponse.self, from: raw)
    }

    private func refreshLiveCropLayer(page: UInt32, pageLayers: [UInt32: CALayer], docLayer: CALayer) {
        guard let crop = model?.crop, crop.active, crop.page == page, let pageLayer = pageLayers[page] else { return }
        lastDocLayer = docLayer
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        let overlay = cropLayer ?? {
            let made = CropLiveOverlayLayer()
            docLayer.addSublayer(made)
            cropLayer = made
            return made
        }()
        if overlay.superlayer !== docLayer {
            overlay.removeFromSuperlayer()
            docLayer.addSublayer(overlay)
        }
        cropLayerPage = page

        let isDragging = cropDrag?.page == page
        let isHolding = !isDragging && pendingCropHold?.page == page
        var liveRect: CGRect?
        var shiftDelta: CGPoint?
        var pinnedContentRect: [Float]?
        var pinnedRevealRect: [Float]?
        var shownRevImg: CGImage?
        if let cd = cropDrag, cd.page == page {
            switch cd.mode {
            case .shift:
                liveRect = cd.startRect
                shiftDelta = CGPoint(x: cd.currentRect.minX - cd.startRect.minX, y: cd.currentRect.minY - cd.startRect.minY)
            case .handle:
                liveRect = cd.currentRect
            }
            shownRevImg = revealImage(for: crop)
        } else if let hold = pendingCropHold, hold.page == page {
            liveRect = hold.liveRect
            shiftDelta = hold.shiftDelta
            pinnedContentRect = hold.origContentRect
            pinnedRevealRect = hold.origRevealRect
            // Never load a replacement reveal while the previous image remains pinned (enforces strict single
            // reveal <= 4 MiB host budget, and immediately returns nil on memory pressure — Astra Round 2 B2).
            shownRevImg = SharedThumbImageCache.shared.cachedRevealImage(id: hold.origRevealImageId)
        } else {
            // Pre-warm the single reveal image at rest so frame 0 of dragging has zero allocation.
            _ = revealImage(for: crop)
            shownRevImg = nil
        }
        onLiveTileShift?(page, shiftDelta)
        overlay.update(
            page: page,
            pageLayer: pageLayer,
            docLayer: docLayer,
            allPageLayers: pageLayers,
            crop: crop,
            liveRect: liveRect,
            shiftDelta: shiftDelta,
            snapFeedback: isDragging ? cropSnapFeedback : nil,
            revealImage: shownRevImg,
            pinnedContentRect: pinnedContentRect,
            pinnedRevealRect: pinnedRevealRect,
            isDragging: isDragging,
            isHolding: isHolding,
            mag: lastMag,
            backing: lastBacking
        )
        CATransaction.commit()
    }

    /// Called by `PageArea` when stale tiles detach on `page`, marking replacement in progress ONLY once
    /// the fallback generation is no longer active (Astra Round 3 S1).
    func notePageTileDetached(page: UInt32) {
        guard var hold = pendingCropHold, hold.page == page else { return }
        // Ignore any detach while `previewReady == false` (fallback generation still active).
        if model?.crop?.previewReady == false { return }
        hold.sawDetach = true
        pendingCropHold = hold
    }

    func updateM5Drag(atDocument point: NSPoint, pageLayers: [UInt32: CALayer], documentView: NSView) -> Bool {
        guard let docLayer = documentView.layer else { return false }
        if var pd = placeDrag, let pageLayer = pageLayers[pd.page] {
            let pt = docLayer.convert(point, to: pageLayer)
            pd.currentRect = CGRect(
                x: min(pd.startPt.x, pt.x),
                y: min(pd.startPt.y, pt.y),
                width: abs(pt.x - pd.startPt.x),
                height: abs(pt.y - pd.startPt.y)
            )
            placeDrag = pd
            if let layer = layers[pd.page] {
                layer.livePlaceRect = pd.currentRect
                layer.setNeedsDisplay()
            }
            return true
        }
        if var cd = cropDrag, let pageLayer = pageLayers[cd.page] {
            let pt = docLayer.convert(point, to: pageLayer)
            let dx = pt.x - cd.startPt.x
            let dy = pt.y - cd.startPt.y
            // Convert 8 screen points through the complete page-to-view transform (pageLayer fit + rotation + scrollView magnification; Astra S5).
            let snapEnabled = !NSEvent.modifierFlags.contains(.option)
            let snapTol: CGFloat
            if snapEnabled {
                let p0Doc = pageLayer.convert(CGPoint.zero, to: docLayer)
                let p1Doc = pageLayer.convert(CGPoint(x: 1, y: 0), to: docLayer)
                let pageToDoc = max(hypot(p1Doc.x - p0Doc.x, p1Doc.y - p0Doc.y), 0.001)
                let pageToView = max(pageToDoc * lastMag, 0.01)
                snapTol = 8.0 / pageToView
            } else {
                snapTol = 0.0
            }
            var r = cd.startRect
            switch cd.mode {
            case .shift:
                let q = String(
                    format: "crop_snap:shift:%.4f,%.4f,%.4f,%.4f:%.4f,%.4f:%.4f",
                    cd.startRect.minX, cd.startRect.minY, cd.startRect.width, cd.startRect.height,
                    dx, dy, snapTol
                )
                if let resp = queryRustCropSnap(q), resp.delta.count == 2 {
                    r = cd.startRect.offsetBy(dx: CGFloat(resp.delta[0]), dy: CGFloat(resp.delta[1]))
                    cropSnapFeedback = CropSnapFeedback(
                        guideXInPage: resp.guideX.map { CGFloat($0) },
                        guideYInPage: resp.guideY.map { CGFloat($0) },
                        badge: resp.badge
                    )
                } else {
                    r = cd.startRect.offsetBy(dx: dx, dy: dy)
                    cropSnapFeedback = nil
                }
            case let .handle(idx):
                // Delegate edge selection, minimum-span clamping, and snapping completely to Rust (Astra Round 2 S5).
                let q = String(
                    format: "crop_snap:resize:%d:%.4f,%.4f,%.4f,%.4f:%.4f,%.4f:%.4f",
                    idx, cd.startRect.minX, cd.startRect.minY, cd.startRect.width, cd.startRect.height,
                    dx, dy, snapTol
                )
                if let resp = queryRustCropSnap(q), resp.rect.count == 4 {
                    r = CGRect(x: CGFloat(resp.rect[0]), y: CGFloat(resp.rect[1]), width: CGFloat(resp.rect[2]), height: CGFloat(resp.rect[3]))
                    cropSnapFeedback = CropSnapFeedback(
                        guideXInPage: resp.guideX.map { CGFloat($0) },
                        guideYInPage: resp.guideY.map { CGFloat($0) },
                        badge: resp.badge
                    )
                } else {
                    r = cd.startRect
                    cropSnapFeedback = nil
                }
            }
            cd.currentRect = r
            cropDrag = cd
            refreshLiveCropLayer(page: cd.page, pageLayers: pageLayers, docLayer: docLayer)
            return true
        }
        return false
    }

    func endM5Drag(pageLayers: [UInt32: CALayer], docLayer: CALayer?) -> Bool {
        if let pd = placeDrag {
            placeDrag = nil
            if let layer = layers[pd.page] {
                layer.livePlaceRect = nil
                layer.setNeedsDisplay()
            }
            guard let m = model, m.tabId == pd.tabId, m.page == pd.page, m.placeBoxMode else { return true }
            if pd.currentRect.width >= 18 && pd.currentRect.height >= 12 {
                let r = pd.currentRect
                let csv = String(format: "%.2f,%.2f,%.2f,%.2f", r.minX, r.minY, r.maxX, r.maxY)
                _ = core.act(action: .textEdit(op: "place_box", text: csv, x: Double(pd.page), y: 1.0, flags: pd.tabId))
            } else {
                _ = core.act(action: .textEdit(op: "place_box", text: "", x: pd.startDoc.x, y: pd.startDoc.y, flags: pd.tabId))
            }
            return true
        }
        if let cd = cropDrag {
            cropDrag = nil
            cropSnapFeedback = nil
            guard let crop = model?.crop, crop.active, crop.tabId == cd.tabId, crop.page == cd.page else {
                releaseCropHold(pageLayers: pageLayers, docLayer: docLayer)
                onLiveTileShift?(cd.page, nil)
                return true
            }
            let curBounds = pageLayers[cd.page]?.bounds ?? .zero
            // Protected tabs intentionally skip disk previews (Rule 5), so never hold a shift/veil after release (Astra S2).
            let allowHold = !crop.protectedTab
            let pinnedRevId: UInt64 = (allowHold && revealImage(for: crop) != nil) ? crop.revealImageId : 0
            switch cd.mode {
            case .shift:
                let dx = cd.currentRect.minX - cd.startRect.minX
                let dy = cd.currentRect.minY - cd.startRect.minY
                if abs(dx) >= 1.0 || abs(dy) >= 1.0 {
                    if allowHold {
                        nextHoldId &+= 1
                        let hid = nextHoldId
                        pendingCropHold = (
                            hid, cd.tabId, cd.page, crop.pdfVisibleBox, crop.overrideGen, curBounds, lastMag,
                            cd.startRect, CGPoint(x: dx, y: dy), crop.contentRect, crop.revealRect, pinnedRevId,
                            false, false, CACurrentMediaTime() + 1.5
                        )
                        scheduleCropHoldExpiry(holdId: hid, page: cd.page)
                    } else {
                        releaseCropHold()
                        onLiveTileShift?(cd.page, nil)
                    }
                    let csv = String(format: "%.2f,%.2f", dx, dy)
                    _ = core.act(action: .textEdit(op: "crop_shift", text: csv, x: Double(cd.tabId), y: Double(cd.page), flags: 1))
                } else {
                    releaseCropHold()
                    onLiveTileShift?(cd.page, nil)
                }
            case .handle:
                let r = cd.currentRect
                if abs(r.minX - cd.startRect.minX) >= 1.0 || abs(r.minY - cd.startRect.minY) >= 1.0
                    || abs(r.maxX - cd.startRect.maxX) >= 1.0 || abs(r.maxY - cd.startRect.maxY) >= 1.0 {
                    if allowHold {
                        nextHoldId &+= 1
                        let hid = nextHoldId
                        pendingCropHold = (
                            hid, cd.tabId, cd.page, crop.pdfVisibleBox, crop.overrideGen, curBounds, lastMag,
                            r, nil, crop.contentRect, crop.revealRect, pinnedRevId,
                            false, false, CACurrentMediaTime() + 1.5
                        )
                        scheduleCropHoldExpiry(holdId: hid, page: cd.page)
                    } else {
                        releaseCropHold()
                    }
                    let csv = String(format: "%.2f,%.2f,%.2f,%.2f", r.minX, r.minY, r.maxX, r.maxY)
                    _ = core.act(action: .textEdit(op: "crop_set_box", text: csv, x: Double(cd.tabId), y: Double(cd.page), flags: 1))
                } else {
                    releaseCropHold()
                }
            }
            if let doc = docLayer ?? lastDocLayer {
                refreshLiveCropLayer(page: cd.page, pageLayers: pageLayers, docLayer: doc)
            }
            return true
        }
        return false
    }

    func sync(
        pageLayers: [UInt32: CALayer],
        documentView: NSView,
        scrollView: NSScrollView,
        backing: Double,
        isQuiet: Bool,
        isReadingPane: Bool,
        forceRedraw: Bool = false
    ) {
        if !isReadingPane {
            clear()
            model = nil
            lastVersion = 0
            lastDraftBlockId = nil
            return
        }
        let raw = textEditorOverlayJson(core: core)
        guard let data = raw.data(using: .utf8),
              let next = try? JSONDecoder().decode(TextEditorOverlayModel.self, from: data)
        else {
            // Fail closed: clear stale overlays & live transforms if decode ever fails (Astra S4).
            clear()
            model = nil
            return
        }

        if (!next.active && next.committedOverlays.isEmpty) || next.tabId != lastTabId || next.page != lastPage {
            fonts.clear()
        }
        lastTabId = next.tabId
        lastPage = next.page

        let versionChanged = next.version != lastVersion
        let nextDraftId = next.draft?.blockId
        let draftOpenedOrSwitched = nextDraftId != nil && nextDraftId != lastDraftBlockId
        let draftClosed = nextDraftId == nil && lastDraftBlockId != nil
        // B1: Cancel any in-flight crop or text-box drag immediately if mode/tool/tab/page changes.
        if let cd = cropDrag, next.crop?.active != true || next.crop?.tabId != cd.tabId || next.crop?.page != cd.page {
            cropDrag = nil
            cropSnapFeedback = nil
            onLiveTileShift?(cd.page, nil)
        }
        let curMag = max(scrollView.magnification, 0.01)
        if var hold = pendingCropHold {
            let expired = CACurrentMediaTime() >= hold.expiresAt
            let zoomed = abs(curMag - hold.startMag) > 0.001
            let wrongTarget = next.crop?.active != true || next.crop?.tabId != hold.tabId || next.crop?.page != hold.page
            let ready = next.crop?.previewReady ?? true
            let covered = next.crop?.tilesCovered ?? true
            let genChanged = next.crop.map { $0.overrideGen != hold.prevOverrideGen } ?? true
            let boxChanged = next.crop.map { $0.pdfVisibleBox != hold.prevPdfBox } ?? true
            let boundsChanged = pageLayers[hold.page].map { $0.bounds != hold.prevBounds } ?? false
            if !ready && !genChanged {
                // Replacement preview is still building while fallback preview remains active; ignore any unrelated
                // tile churn until the new preview generation actually installs (Astra S1).
                hold.sawDetach = false
                hold.tileArrived = false
                pendingCropHold = hold
            }
            // Release on explicit cancellation (`zoomed || wrongTarget`), on exact visible-cell coverage of the
            // matching replacement generation, OR on expiry ONLY when idle (`ready && covered` — refused/no-op/failed
            // crop with nothing still building or rendering; Astra Round 6 S1).
            if zoomed
                || wrongTarget
                || (expired && ready && covered)
                || (ready && covered && genChanged && hold.sawDetach)
                || (ready && covered && boxChanged && hold.sawDetach && hold.prevOverrideGen == 0)
                || (ready && covered && boundsChanged)
            {
                releaseCropHold()
            }
        }
        // Keep the held original reveal resident while a valid crop hold awaits replacement coverage even when
        // Rust temporarily clears `revealImageId` to 0 for the new geometry (Astra Round 3 B2).
        if next.crop?.active != true || next.crop?.protectedTab == true || (pendingCropHold == nil && next.crop?.revealImageId == 0) {
            releaseOwnedReveal()
        }
        if let pd = placeDrag, !next.placeBoxMode || next.tabId != pd.tabId || next.page != pd.page {
            placeDrag = nil
        }
        model = next
        lastVersion = next.version
        lastDraftBlockId = nextDraftId
        lastMag = max(scrollView.magnification, 0.01)
        lastBacking = CGFloat(max(backing, 1.0))

        if inputView.superview !== documentView {
            documentView.addSubview(inputView)
        }
        inputView.isHidden = next.draft == nil

        // Take first responder ONLY when a draft newly opens/switches — NEVER steal focus from Find or Palette on background sync (Significant #7).
        if !isQuiet, let window = scrollView.window {
            if draftOpenedOrSwitched {
                if window.firstResponder !== inputView {
                    window.makeFirstResponder(inputView)
                }
            } else if draftClosed && window.firstResponder === inputView {
                window.makeFirstResponder(window.contentView)
            }
        }

        inputView.caretScreenRect = { [weak self, weak documentView, weak scrollView] in
            guard let self, let draft = self.model?.draft, let caret = draft.caretRect, caret.count == 4,
                  let pageLayer = pageLayers[self.model?.page ?? 0],
                  let doc = documentView, let docLayer = doc.layer, let win = scrollView?.window
            else { return .zero }
            let inPage = CGRect(x: CGFloat(caret[0]), y: CGFloat(caret[1]), width: CGFloat(caret[2]), height: CGFloat(caret[3]))
            let inDoc = pageLayer.convert(inPage, to: docLayer)
            let inWin = doc.convert(inDoc, to: nil)
            return win.convertToScreen(inWin)
        }

        var neededPages: Set<UInt32> = []
        if next.active && (!next.blocks.isEmpty || next.draft != nil || next.placeBoxMode) {
            neededPages.insert(next.page)
        }
        var committedByPage: [UInt32: [TextCommittedOverlay]] = [:]
        for ov in next.committedOverlays {
            neededPages.insert(ov.page)
            committedByPage[ov.page, default: []].append(ov)
        }

        // GPU Crop Overlay layer in document coordinates (zero CPU bitmap allocation, never unmasks pageLayer — Astra S3/S4).
        let cropPage: UInt32? = (next.crop?.active == true) ? next.crop?.page : nil
        if let cp = cropPage, pageLayers[cp] != nil, let docLayer = documentView.layer {
            if let prev = cropLayerPage, prev != cp {
                onLiveTileShift?(prev, nil)
            }
            refreshLiveCropLayer(page: cp, pageLayers: pageLayers, docLayer: docLayer)
        } else {
            if let prev = cropLayerPage {
                onLiveTileShift?(prev, nil)
            }
            cropLayer?.removeFromSuperlayer()
            cropLayer = nil
            cropLayerPage = nil
        }

        // Remove stale text bitmap layers from pages that no longer need text overlays.
        for (page, layer) in layers where !neededPages.contains(page) || pageLayers[page] == nil {
            layer.removeFromSuperlayer()
            layers.removeValue(forKey: page)
            lastFrames.removeValue(forKey: page)
        }

        let mag = max(scrollView.magnification, 0.01)
        let visibleDoc = scrollView.contentView.bounds
        let maxPixels = Double(max(next.maxBitmapBytes, 1024 * 1024) / 4)

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for page in neededPages {
            guard let parent = pageLayers[page], let docLayer = documentView.layer else { continue }
            let pageBlocks = (next.active && page == next.page) ? next.blocks : []
            let pageDraft = (next.active && page == next.page) ? next.draft : nil
            let pageCommitted = committedByPage[page] ?? []
            let useFullPage = next.placeBoxMode && page == next.page

            let contentRect = useFullPage
                ? parent.bounds
                : computeContentBounds(blocks: pageBlocks, draft: pageDraft, committed: pageCommitted).intersection(parent.bounds)
            let visibleInPage = parent.convert(visibleDoc, from: docLayer)
                .insetBy(dx: -32, dy: -32)
                .intersection(parent.bounds)
            let targetFrame = contentRect.intersection(visibleInPage).integral

            if targetFrame.isNull || targetFrame.width < 1 || targetFrame.height < 1 {
                layers.removeValue(forKey: page)?.removeFromSuperlayer()
                lastFrames.removeValue(forKey: page)
                continue
            }

            let frameChanged = lastFrames[page] != targetFrame
            if !versionChanged && !forceRedraw && !frameChanged && layers[page]?.superlayer === parent {
                continue
            }
            lastFrames[page] = targetFrame

            let layer = layers[page] ?? {
                let made = TextEditorCanvasLayer()
                parent.addSublayer(made)
                layers[page] = made
                return made
            }()
            if layer.superlayer !== parent {
                layer.removeFromSuperlayer()
                parent.addSublayer(layer)
            }

            // Hard integer backing-store byte cap: guarantee `ceil(w * scale) * ceil(h * scale) <= maxPixels` (Astra M4 R3 #6).
            let pageScale = max(parent.affineTransform().a.magnitude + parent.affineTransform().b.magnitude, 0.001)
            var scale = CGFloat(max(backing, 1.0)) * min(max(pageScale * mag, 0.05), 4.0)
            let w = Double(targetFrame.width)
            let h = Double(targetFrame.height)
            let backingPixels: (CGFloat) -> Double = { s in
                ceil(w * Double(s)) * ceil(h * Double(s))
            }
            if w > 0 && h > 0 && backingPixels(scale) > maxPixels {
                var s = CGFloat(floor(sqrt(maxPixels / (w * h)) * 10000.0) / 10000.0)
                while s > 0 && backingPixels(s) > maxPixels {
                    s = CGFloat(floor(Double(s) * 10000.0 - 1.0) / 10000.0)
                }
                scale = s
            }
            if scale <= 0 || backingPixels(scale) > maxPixels {
                layers.removeValue(forKey: page)?.removeFromSuperlayer()
                lastFrames.removeValue(forKey: page)
                continue
            }

            var resolvedFonts: [String: CTFont] = [:]
            if let d = pageDraft {
                collectFonts(into: &resolvedFonts, fontSize: CGFloat(d.fontSize), lines: d.lines)
            }
            for ov in pageCommitted {
                collectFonts(into: &resolvedFonts, fontSize: CGFloat(ov.fontSize), lines: ov.lines)
            }

            layer.frame = targetFrame
            layer.originOffset = targetFrame.origin
            layer.contentsScale = scale
            layer.invScale = 1.0 / max(pageScale * mag, 0.25)
            layer.accentColor = Theme.accent.cg
            layer.blocks = pageBlocks
            layer.draft = pageDraft
            layer.committed = pageCommitted
            layer.crop = nil
            layer.liveCropRect = nil
            layer.livePlaceRect = (placeDrag?.page == page) ? placeDrag?.currentRect : nil
            layer.resolvedFonts = resolvedFonts
            layer.setNeedsDisplay()
            if isQuiet {
                layer.displayIfNeeded()
            }
        }
        CATransaction.commit()
    }

    private func collectFonts(into map: inout [String: CTFont], fontSize: CGFloat, lines: [TextOverlayLine]) {
        for line in lines {
            for run in line.runs {
                let key = "\(run.fontKey)|\(fontSize)"
                if map[key] == nil {
                    map[key] = fonts.ctFont(core: core, fontKey: run.fontKey, size: fontSize)
                }
            }
        }
    }

    private func computeContentBounds(
        blocks: [TextOverlayBlock],
        draft: TextOverlayDraft?,
        committed: [TextCommittedOverlay]
    ) -> CGRect {
        var union = CGRect.null
        for b in blocks where !b.active && b.hovered && b.editable {
            union = union.union(TextEditorCanvasLayer.cgRect(b.rect).insetBy(dx: -8, dy: -8))
        }
        if let d = draft {
            union = union.union(TextEditorCanvasLayer.cgRect(d.rect).insetBy(dx: -12, dy: -12))
            union = union.union(TextEditorCanvasLayer.cgRect(d.maskRect).insetBy(dx: -8, dy: -8))
            if let br = d.overflowBannerRect {
                union = union.union(TextEditorCanvasLayer.cgRect(br).insetBy(dx: -24, dy: -8))
            }
        }
        for ov in committed where ov.blockId != draft?.blockId {
            union = union.union(TextEditorCanvasLayer.cgRect(ov.rect).insetBy(dx: -8, dy: -8))
            union = union.union(TextEditorCanvasLayer.cgRect(ov.maskRect).insetBy(dx: -8, dy: -8))
        }
        return union
    }

    func clear() {
        cancelCropHoldTimer()
        for layer in layers.values { layer.removeFromSuperlayer() }
        layers.removeAll()
        if let prev = cropLayerPage {
            onLiveTileShift?(prev, nil)
        }
        if let hold = pendingCropHold {
            onLiveTileShift?(hold.page, nil)
            onReleaseCropHold?(hold.page)
        }
        cropLayer?.removeFromSuperlayer()
        cropLayer = nil
        cropLayerPage = nil
        pendingCropHold = nil
        cropDrag = nil
        cropSnapFeedback = nil
        releaseOwnedReveal()
        placeDrag = nil
        lastFrames.removeAll()
        lastVersion = 0
        lastTabId = 0
        lastPage = 0
        fonts.clear()
        inputView.isHidden = true
    }

    func hidePage(_ page: UInt32) {
        layers.removeValue(forKey: page)?.removeFromSuperlayer()
        if cropLayerPage == page {
            cropLayer?.removeFromSuperlayer()
            cropLayer = nil
            cropLayerPage = nil
            cropSnapFeedback = nil
            releaseOwnedReveal()
        }
        if pendingCropHold?.page == page {
            cancelCropHoldTimer()
            pendingCropHold = nil
            onReleaseCropHold?(page)
        }
        onLiveTileShift?(page, nil)
        lastFrames.removeValue(forKey: page)
    }

    var hoveredEditable: Bool {
        guard let m = model, m.acceptsPointer else { return false }
        return m.blocks.contains(where: { $0.hovered && $0.editable })
    }

    func handleClick(atDocument point: NSPoint, clicks: Int, shift: Bool) {
        let flags = UInt32(max(min(clicks, 4), 1)) | (shift ? (1 << 8) : 0)
        _ = core.act(action: .textEdit(op: "click", text: "", x: point.x, y: point.y, flags: flags))
    }

    func handleHover(atDocument point: NSPoint) {
        _ = core.act(action: .textEdit(op: "hover", text: "", x: point.x, y: point.y, flags: 0))
    }
}
