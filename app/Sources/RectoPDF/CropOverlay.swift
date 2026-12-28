import AppKit
import QuartzCore

/// Pure GPU CoreAnimation layer rendering the live interactive Page Crop / Uncrop overlay in document coordinates
/// (owner, 2026-12-28; Astra S3/S4).
///
/// Attached to `documentView.layer` (never unmasking `pageLayer`, so PDF content stays strictly clipped forever):
/// - Trimming veil is clipped strictly to `pageBoundsInDoc` (`pageBoundsInDoc` minus `activeInDoc ∩ pageBoundsInDoc`),
///   so cropping inward visibly trims the page at 120 fps and can never paint a single pixel outside the page.
/// - Expansion preview and clipped-content outline are clamped to `safeExpansionBounds` (constrained against all
///   neighboring `pageLayers`), so dragging past the page edge never obscures neighboring pages.
/// - Shifting content slides the actual rendered PDF tile sublayers live inside the clipped `pageLayer` via `CATransform3D`.
/// One predefined ISO standard paper size in shown page-layer local coordinates for magnetic crop snapping.
struct CropSnapSizeModel: Decodable {
    let label: String
    let shortShown: Float
    let longShown: Float

    enum CodingKeys: String, CodingKey {
        case label
        case shortShown = "short_shown"
        case longShown = "long_shown"
    }
}

/// Rust-decided Crop / Uncrop overlay geometry in shown page-layer coordinates (Edit Mode M5).
struct CropOverlayModel: Decodable {
    let active: Bool
    let tabId: UInt32
    let page: UInt32
    let protectedTab: Bool
    let loading: Bool
    let previewReady: Bool
    let overrideGen: UInt64
    let tilesCovered: Bool
    let revealRect: [Float]?
    let revealImageId: UInt64
    let snapSizes: [CropSnapSizeModel]
    let isLandscape: Bool
    let activePaper: String?
    let applyAll: Bool
    let hasBoxEdit: Bool
    let hasClippedContent: Bool
    let visibleRect: [Float]
    let contentRect: [Float]?
    let pdfVisibleBox: [Float]
    let summary: String
    let fitLabel: String

    enum CodingKeys: String, CodingKey {
        case active, page, loading, summary
        case tabId = "tab_id"
        case protectedTab = "protected_tab"
        case previewReady = "preview_ready"
        case overrideGen = "override_gen"
        case tilesCovered = "tiles_covered"
        case revealRect = "reveal_rect"
        case revealImageId = "reveal_image_id"
        case snapSizes = "snap_sizes"
        case isLandscape = "is_landscape"
        case activePaper = "active_paper"
        case applyAll = "apply_all"
        case hasBoxEdit = "has_box_edit"
        case hasClippedContent = "has_clipped_content"
        case visibleRect = "visible_rect"
        case contentRect = "content_rect"
        case pdfVisibleBox = "pdf_visible_box"
        case fitLabel = "fit_label"
    }
}

/// Rust-decided magnetic snap response decoded from `crop_snap:*` (zero policy or wording in Swift — AGENTS.md Rule 2; Astra B3 + S6).
struct CropSnapResponse: Decodable {
    let rect: [Float]
    let delta: [Float]
    let guideX: Float?
    let guideY: Float?
    let badge: String

    enum CodingKeys: String, CodingKey {
        case rect, delta, badge
        case guideX = "guide_x"
        case guideY = "guide_y"
    }
}

/// Active magnetic snap visual state supplied by Rust and drawn by `CropLiveOverlayLayer`.
struct CropSnapFeedback {
    /// Optional vertical alignment guide x-coordinate in shown page-layer local coordinates.
    let guideXInPage: CGFloat?
    /// Optional horizontal alignment guide y-coordinate in shown page-layer local coordinates.
    let guideYInPage: CGFloat?
    /// Complete Rust-formatted live badge string (e.g. `"Snap: A4 · 595 × 842 pt"` or `"595 × 842 pt"`).
    let badge: String
}

/// Pure hit-testing & pixel-decoding helpers for the Crop tool (compartmentalized in `CropOverlay.swift`).
enum CropInteractions {
    /// Picks the NEAREST Crop handle (0=TL, 1=T, 2=TR, 3=R, 4=BR, 5=B, 6=BL, 7=L) within `hitRadius` so narrow
    /// pages (e.g. 20-unit-wide `/UserUnit=2`) select the edge midpoint instead of an adjacent corner (Astra Round 3 S5).
    static func hitTestHandle(point pt: CGPoint, base: CGRect, hitRadius: CGFloat) -> Int? {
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
        var bestIdx: Int?
        var bestDist = hitRadius
        for (idx, hp) in handles.enumerated() {
            let d = hypot(pt.x - hp.x, pt.y - hp.y)
            guard d <= hitRadius else { continue }
            let isEdge = (idx % 2 == 1)
            let bestIsEdge = bestIdx.map { $0 % 2 == 1 } ?? false
            if bestIdx == nil || d < bestDist || (d == bestDist && isEdge && !bestIsEdge) {
                bestIdx = idx
                bestDist = d
            }
        }
        return bestIdx
    }

    /// Decodes `[width_u32_le, height_u32_le, ...bgra]` from Rust's sandboxed reveal cache into `(CGImage, byteCount)`.
    static func decodeRevealImage(raw: Data) -> (CGImage, Int)? {
        guard raw.count >= 8 else { return nil }
        let width = raw.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 0, as: UInt32.self) }
        let height = raw.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 4, as: UInt32.self) }
        guard width > 0, height > 0, width <= 1024, height <= 1024 else { return nil }
        let pixelBytes = Int(width) * Int(height) * 4
        guard raw.count == 8 + pixelBytes else { return nil }
        let pixels = Data(raw.dropFirst(8))
        guard let provider = CGDataProvider(data: pixels as CFData) else { return nil }
        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        guard let img = CGImage(
            width: Int(width),
            height: Int(height),
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: Int(width) * 4,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: bitmapInfo,
            provider: provider,
            decode: nil,
            shouldInterpolate: true,
            intent: .defaultIntent
        ) else { return nil }
        return (img, pixelBytes)
    }
}

@MainActor final class CropLiveOverlayLayer: CALayer {
    private let expandLayer = CAShapeLayer()
    private let revealContainer = CALayer()
    private let revealMask = CAShapeLayer()
    private let revealLayer = CALayer()
    private let veilLayer = CAShapeLayer()
    private let contentOutlineLayer = CAShapeLayer()
    private let snapGuideLayer = CAShapeLayer()
    private let gridLayer = CAShapeLayer()
    private let frameLayer = CAShapeLayer()
    private let handleLayers: [CAShapeLayer]
    private let badgeBg = CALayer()
    private let badgeText = CATextLayer()

    override init() {
        var handles: [CAShapeLayer] = []
        handles.reserveCapacity(8)
        for _ in 0..<8 {
            handles.append(CAShapeLayer())
        }
        self.handleLayers = handles
        super.init()
        anchorPoint = .zero
        zPosition = 26
        masksToBounds = false

        expandLayer.fillRule = .evenOdd
        revealMask.fillRule = .evenOdd
        revealContainer.anchorPoint = .zero
        revealContainer.mask = revealMask
        revealLayer.anchorPoint = .zero
        revealLayer.contentsGravity = .resize
        revealLayer.magnificationFilter = .linear
        revealLayer.minificationFilter = .linear
        revealContainer.addSublayer(revealLayer)

        veilLayer.fillRule = .evenOdd
        contentOutlineLayer.fillColor = nil
        snapGuideLayer.fillColor = nil
        gridLayer.fillColor = nil
        frameLayer.fillColor = nil

        addSublayer(expandLayer)
        addSublayer(revealContainer)
        addSublayer(veilLayer)
        addSublayer(contentOutlineLayer)
        addSublayer(snapGuideLayer)
        addSublayer(gridLayer)
        addSublayer(frameLayer)
        for h in handleLayers {
            addSublayer(h)
        }

        badgeBg.cornerRadius = 5
        badgeBg.isHidden = true
        badgeText.alignmentMode = .center
        badgeText.truncationMode = .none
        badgeBg.addSublayer(badgeText)
        addSublayer(badgeBg)
    }

    override init(layer: Any) {
        self.handleLayers = []
        super.init(layer: layer)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    /// Immediately releases the GPU-retained reveal `CGImage` when the shared 4 MiB host cache evicts or clears it (Astra Round 2 B2).
    func clearRevealContents() {
        revealLayer.contents = nil
        revealContainer.isHidden = true
    }

    /// Computes the strict document-space region around `pageFrame` that remains at least `margin` points clear of
    /// EVERY neighboring page layer (vertical, horizontal, AND diagonal such as `TwoUpCover`), without ever letting
    /// handles or strokes bleed into adjacent pages even at 25% zoom when the page gap is smaller than a handle (Astra S3).
    static func strictNeighborClearBounds(for page: UInt32, pageFrame: CGRect, allPageLayers: [UInt32: CALayer], margin: CGFloat) -> CGRect {
        var minX = pageFrame.minX - 2000
        var maxX = pageFrame.maxX + 2000
        var minY = pageFrame.minY - 2000
        var maxY = pageFrame.maxY + 2000
        for (otherPage, otherLayer) in allPageLayers where otherPage != page {
            let of = otherLayer.frame
            if of.maxY <= pageFrame.minY + 1 {
                minY = max(minY, of.maxY + margin)
            } else if of.minY >= pageFrame.maxY - 1 {
                maxY = min(maxY, of.minY - margin)
            } else if of.maxX <= pageFrame.minX + 1 {
                minX = max(minX, of.maxX + margin)
            } else if of.minX >= pageFrame.maxX - 1 {
                maxX = min(maxX, of.minX - margin)
            }
        }
        return CGRect(x: minX, y: minY, width: max(maxX - minX, 0), height: max(maxY - minY, 0))
    }

    /// Computes a document-space expansion bounding box around `pageFrame` that never overlaps any neighboring page layer,
    /// reserving `handlePad` clearance where space permits while always containing `pageFrame` itself (Astra S3).
    static func safeExpansionBounds(for page: UInt32, pageFrame: CGRect, allPageLayers: [UInt32: CALayer], handlePad: CGFloat) -> CGRect {
        let strict = strictNeighborClearBounds(for: page, pageFrame: pageFrame, allPageLayers: allPageLayers, margin: handlePad)
        let minX = min(strict.minX, pageFrame.minX)
        let minY = min(strict.minY, pageFrame.minY)
        let maxX = max(strict.maxX, pageFrame.maxX)
        let maxY = max(strict.maxY, pageFrame.maxY)
        return CGRect(x: minX, y: minY, width: max(maxX - minX, pageFrame.width), height: max(maxY - minY, pageFrame.height))
    }

    func update(
        page: UInt32,
        pageLayer: CALayer,
        docLayer: CALayer,
        allPageLayers: [UInt32: CALayer],
        crop: CropOverlayModel,
        liveRect: CGRect?,
        shiftDelta: CGPoint?,
        snapFeedback: CropSnapFeedback?,
        revealImage: CGImage?,
        pinnedContentRect: [Float]?,
        pinnedRevealRect: [Float]?,
        isDragging: Bool,
        isHolding: Bool,
        mag: CGFloat,
        backing: CGFloat
    ) {
        let baseInPage = TextEditorCanvasLayer.cgRect(crop.visibleRect)
        let activeInPage = liveRect ?? baseInPage
        guard activeInPage.width > 1, activeInPage.height > 1 else {
            isHidden = true
            return
        }
        isHidden = false
        frame = CGRect(origin: .zero, size: docLayer.bounds.size)
        revealContainer.frame = bounds

        let invScale = 1.0 / max(mag, 0.25)
        let pageInDoc = pageLayer.convert(pageLayer.bounds, to: docLayer)
        let hs = min(8.0 * invScale, min(pageInDoc.width, pageInDoc.height) * 0.25)
        let handleStroke = max(1.25 * invScale, 0.5)
        let handlePad = ceil(hs * 0.5 + handleStroke * 0.5) + 2.0
        let safeBounds = Self.safeExpansionBounds(for: page, pageFrame: pageInDoc, allPageLayers: allPageLayers, handlePad: handlePad)
        let activeInDoc = pageLayer.convert(activeInPage, to: docLayer).intersection(safeBounds)
        guard !activeInDoc.isNull, activeInDoc.width > 1, activeInDoc.height > 1 else {
            isHidden = true
            return
        }

        let accent = Theme.accent.cg
        let lw = max(1.5 * invScale, 0.5)
        let activeCrop = isDragging || isHolding

        // 1. Live crop veil strictly inside `pageInDoc` (`pageInDoc` minus `activeInDoc ∩ pageInDoc`, Astra S3).
        if activeCrop && shiftDelta == nil && activeInPage != baseInPage {
            let trimmedHole = activeInDoc.intersection(pageInDoc)
            let veilPath = CGMutablePath()
            veilPath.addRect(pageInDoc)
            if !trimmedHole.isNull && trimmedHole.width > 0 && trimmedHole.height > 0 {
                veilPath.addRect(trimmedHole)
            }
            veilLayer.path = veilPath
            veilLayer.fillColor = Theme.margin.ns.withAlphaComponent(0.92).cgColor
            veilLayer.isHidden = false
        } else {
            veilLayer.isHidden = true
        }

        // 2. Live expansion preview clamped to `safeBounds` so it never covers neighboring pages (Astra S3).
        let expandsOut = activeInDoc.minX < pageInDoc.minX - 0.5
            || activeInDoc.minY < pageInDoc.minY - 0.5
            || activeInDoc.maxX > pageInDoc.maxX + 0.5
            || activeInDoc.maxY > pageInDoc.maxY + 0.5
        if expandsOut && shiftDelta == nil {
            let expPath = CGMutablePath()
            expPath.addRect(activeInDoc)
            let overlap = activeInDoc.intersection(pageInDoc)
            if !overlap.isNull && overlap.width > 0 && overlap.height > 0 {
                expPath.addRect(overlap)
            }
            expandLayer.path = expPath
            expandLayer.fillColor = Theme.accent.ns.withAlphaComponent(Theme.dark ? 0.14 : 0.08).cgColor
            expandLayer.isHidden = false
        } else {
            expandLayer.isHidden = true
        }

        // 2b. Live reveal of previously cropped/clipped image pixels BEFORE mouse release (owner, 2026-12-28).
        // Uses pinned pre-shift `pinnedRevealRect` during post-release hold so shiftDelta is never applied twice (Astra S7).
        let effectiveRevealRect = (isHolding && !isDragging) ? pinnedRevealRect : crop.revealRect
        if activeCrop, let img = revealImage, let rr = effectiveRevealRect {
            let revealInPage = TextEditorCanvasLayer.cgRect(rr)
            if let delta = shiftDelta, abs(delta.x) > 0.5 || abs(delta.y) > 0.5 {
                let shiftedReveal = revealInPage.offsetBy(dx: delta.x, dy: delta.y)
                let shiftedPage = pageLayer.bounds.offsetBy(dx: delta.x, dy: delta.y)
                let shiftedPageInDoc = pageLayer.convert(shiftedPage, to: docLayer)
                let overlap = pageInDoc.intersection(shiftedPageInDoc)
                let maskPath = CGMutablePath()
                maskPath.addRect(pageInDoc)
                if !overlap.isNull && overlap.width > 0 && overlap.height > 0 {
                    maskPath.addRect(overlap)
                }
                revealLayer.frame = pageLayer.convert(shiftedReveal, to: docLayer)
                revealLayer.contents = img
                revealMask.path = maskPath
                revealContainer.isHidden = false
            } else if shiftDelta == nil && expandsOut {
                let overlap = activeInDoc.intersection(pageInDoc)
                let maskPath = CGMutablePath()
                maskPath.addRect(activeInDoc)
                if !overlap.isNull && overlap.width > 0 && overlap.height > 0 {
                    maskPath.addRect(overlap)
                }
                revealLayer.frame = pageLayer.convert(revealInPage, to: docLayer)
                revealLayer.contents = img
                revealMask.path = maskPath
                revealContainer.isHidden = false
            } else {
                revealContainer.isHidden = true
                revealLayer.contents = nil
            }
        } else {
            revealContainer.isHidden = true
            revealLayer.contents = nil
        }

        // 3. Dashed warm amber content outline — visible across the full neighbor-safe area even outside the crop
        // (resting, dragging handles inward/outward, or moving content live with `shiftDelta`; owner, 2026-12-28).
        // Uses pinned pre-shift `pinnedContentRect` during post-release hold so shiftDelta is never applied twice (Astra S7).
        let effectiveContentRect = (isHolding && !isDragging) ? pinnedContentRect : crop.contentRect
        if let cr = effectiveContentRect {
            var cPage = TextEditorCanvasLayer.cgRect(cr)
            if let delta = shiftDelta {
                cPage = cPage.offsetBy(dx: delta.x, dy: delta.y)
            }
            let clippedByActive = cPage.minX < activeInPage.minX - 1.0
                || cPage.minY < activeInPage.minY - 1.0
                || cPage.maxX > activeInPage.maxX + 1.0
                || cPage.maxY > activeInPage.maxY + 1.0
            if crop.hasClippedContent || shiftDelta != nil || clippedByActive {
                let cDoc = pageLayer.convert(cPage, to: docLayer)
                let shown = cDoc.intersection(safeBounds)
                if !shown.isNull, shown.width > 4, shown.height > 4 {
                    let amber = (NSColor.systemOrange.usingColorSpace(.sRGB) ?? .systemOrange).cgColor
                    contentOutlineLayer.path = CGPath(rect: shown, transform: nil)
                    contentOutlineLayer.strokeColor = amber.copy(alpha: 0.92) ?? amber
                    contentOutlineLayer.lineWidth = lw
                    contentOutlineLayer.lineDashPattern = [NSNumber(value: Double(5 * invScale)), NSNumber(value: Double(3 * invScale))]
                    contentOutlineLayer.isHidden = false
                } else {
                    contentOutlineLayer.isHidden = true
                }
            } else {
                contentOutlineLayer.isHidden = true
            }
        } else {
            contentOutlineLayer.isHidden = true
        }

        // 3b. Magnetic alignment guides when moving content snaps to paper edges/center or resizing snaps to orange content edges.
        if isDragging, let snap = snapFeedback, (snap.guideXInPage != nil || snap.guideYInPage != nil) {
            let guideSpan = baseInPage.union(activeInPage)
            let sp = CGMutablePath()
            if let gx = snap.guideXInPage {
                let p0 = pageLayer.convert(CGPoint(x: gx, y: guideSpan.minY), to: docLayer)
                let p1 = pageLayer.convert(CGPoint(x: gx, y: guideSpan.maxY), to: docLayer)
                sp.move(to: CGPoint(x: max(safeBounds.minX, min(safeBounds.maxX, p0.x)), y: max(safeBounds.minY, min(safeBounds.maxY, p0.y))))
                sp.addLine(to: CGPoint(x: max(safeBounds.minX, min(safeBounds.maxX, p1.x)), y: max(safeBounds.minY, min(safeBounds.maxY, p1.y))))
            }
            if let gy = snap.guideYInPage {
                let p0 = pageLayer.convert(CGPoint(x: guideSpan.minX, y: gy), to: docLayer)
                let p1 = pageLayer.convert(CGPoint(x: guideSpan.maxX, y: gy), to: docLayer)
                sp.move(to: CGPoint(x: max(safeBounds.minX, min(safeBounds.maxX, p0.x)), y: max(safeBounds.minY, min(safeBounds.maxY, p0.y))))
                sp.addLine(to: CGPoint(x: max(safeBounds.minX, min(safeBounds.maxX, p1.x)), y: max(safeBounds.minY, min(safeBounds.maxY, p1.y))))
            }
            let guideColor = (NSColor.systemPink.usingColorSpace(.sRGB) ?? .systemPink).cgColor
            snapGuideLayer.path = sp
            snapGuideLayer.strokeColor = guideColor.copy(alpha: 0.90) ?? guideColor
            snapGuideLayer.lineWidth = max(1.25 * invScale, 0.5)
            snapGuideLayer.isHidden = false
        } else {
            snapGuideLayer.isHidden = true
        }

        // 4. Rule-of-thirds alignment grid shown only while actively dragging.
        if isDragging {
            let gp = CGMutablePath()
            for i in 1...2 {
                let f = CGFloat(i) / 3.0
                let gx = activeInDoc.minX + activeInDoc.width * f
                gp.move(to: CGPoint(x: gx, y: activeInDoc.minY))
                gp.addLine(to: CGPoint(x: gx, y: activeInDoc.maxY))
                let gy = activeInDoc.minY + activeInDoc.height * f
                gp.move(to: CGPoint(x: activeInDoc.minX, y: gy))
                gp.addLine(to: CGPoint(x: activeInDoc.maxX, y: gy))
            }
            gridLayer.path = gp
            gridLayer.strokeColor = Theme.accent.ns.withAlphaComponent(0.35).cgColor
            gridLayer.lineWidth = max(0.75 * invScale, 0.25)
            gridLayer.isHidden = false
        } else {
            gridLayer.isHidden = true
        }

        // 5. Main crop frame border.
        let frameRect = activeInDoc.insetBy(dx: 0.5 * lw, dy: 0.5 * lw)
        frameLayer.path = CGPath(rect: frameRect, transform: nil)
        frameLayer.strokeColor = accent
        frameLayer.lineWidth = lw

        // 6. 8 crisp corner & edge handles, independently clamped inside strict neighbor-clear bounds so handles
        // and outer strokes never overlap adjacent pages even at 25% zoom when the page gap is 10 pt (Astra Round 3 S3).
        let handleClearBox = Self.strictNeighborClearBounds(
            for: page,
            pageFrame: pageInDoc,
            allPageLayers: allPageLayers,
            margin: 1.0 + handleStroke * 0.5
        )
        let pts: [CGPoint] = [
            CGPoint(x: activeInDoc.minX, y: activeInDoc.minY),
            CGPoint(x: activeInDoc.midX, y: activeInDoc.minY),
            CGPoint(x: activeInDoc.maxX, y: activeInDoc.minY),
            CGPoint(x: activeInDoc.maxX, y: activeInDoc.midY),
            CGPoint(x: activeInDoc.maxX, y: activeInDoc.maxY),
            CGPoint(x: activeInDoc.midX, y: activeInDoc.maxY),
            CGPoint(x: activeInDoc.minX, y: activeInDoc.maxY),
            CGPoint(x: activeInDoc.minX, y: activeInDoc.midY),
        ]
        let cornerR = 2.0 * invScale
        for (idx, pt) in pts.enumerated() where idx < handleLayers.count {
            let h = handleLayers[idx]
            var hx = pt.x - hs * 0.5
            var hy = pt.y - hs * 0.5
            if handleClearBox.width > 0 && handleClearBox.height > 0 {
                if hx < handleClearBox.minX { hx = handleClearBox.minX }
                if hx + hs > handleClearBox.maxX { hx = max(handleClearBox.minX, handleClearBox.maxX - hs) }
                if hy < handleClearBox.minY { hy = handleClearBox.minY }
                if hy + hs > handleClearBox.maxY { hy = max(handleClearBox.minY, handleClearBox.maxY - hs) }
            }
            let hr = CGRect(x: hx, y: hy, width: hs, height: hs).intersection(handleClearBox)
            if hr.isNull || hr.width < 1 || hr.height < 1 {
                h.isHidden = true
            } else {
                h.path = CGPath(roundedRect: hr, cornerWidth: cornerR, cornerHeight: cornerR, transform: nil)
                h.fillColor = NSColor.white.cgColor
                h.strokeColor = accent
                h.lineWidth = handleStroke
                h.isHidden = isHolding && !isDragging
            }
        }

        // 7. Live floating dimensions/shift/snap badge formatted entirely by Rust (AGENTS.md Rule 2; Astra B3 + S6).
        if isDragging, let label = snapFeedback?.badge, !label.isEmpty {
            let fontPt = 11.0 * invScale
            let padX = 8.0 * invScale
            let padY = 3.0 * invScale
            let estW = CGFloat(label.count) * fontPt * 0.62 + padX * 2
            let estH = fontPt * 1.35 + padY * 2
            let bx = activeInDoc.midX - estW * 0.5
            let by = max(activeInDoc.minY + 10 * invScale, pageInDoc.minY + 8 * invScale)
            badgeBg.frame = CGRect(x: bx, y: by, width: estW, height: estH)
            badgeBg.cornerRadius = 5.0 * invScale
            badgeBg.backgroundColor = NSColor(calibratedWhite: 0.10, alpha: 0.86).cgColor
            badgeBg.isHidden = false
            badgeText.frame = CGRect(x: 0, y: padY * 0.75, width: estW, height: estH - padY)
            badgeText.font = NSFont.monospacedDigitSystemFont(ofSize: fontPt, weight: .semibold)
            badgeText.fontSize = fontPt
            badgeText.foregroundColor = NSColor.white.cgColor
            badgeText.contentsScale = max(backing, 2.0)
            badgeText.string = label
        } else {
            badgeBg.isHidden = true
        }
    }
}
