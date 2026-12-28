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
@MainActor final class CropLiveOverlayLayer: CALayer {
    private let expandLayer = CAShapeLayer()
    private let veilLayer = CAShapeLayer()
    private let contentOutlineLayer = CAShapeLayer()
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
        veilLayer.fillRule = .evenOdd
        contentOutlineLayer.fillColor = nil
        gridLayer.fillColor = nil
        frameLayer.fillColor = nil

        addSublayer(expandLayer)
        addSublayer(veilLayer)
        addSublayer(contentOutlineLayer)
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

        let invScale = 1.0 / max(mag, 0.25)
        let pageInDoc = pageLayer.convert(pageLayer.bounds, to: docLayer)
        let baseInDoc = pageLayer.convert(baseInPage, to: docLayer)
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
            expPath.addRect(pageInDoc)
            expandLayer.path = expPath
            expandLayer.fillColor = Theme.accent.ns.withAlphaComponent(Theme.dark ? 0.14 : 0.08).cgColor
            expandLayer.isHidden = false
        } else {
            expandLayer.isHidden = true
        }

        // 3. Dashed warm amber outline when PDF content extends outside the page box, clamped to `safeBounds`.
        if crop.hasClippedContent, let cr = crop.contentRect {
            let cDoc = pageLayer.convert(TextEditorCanvasLayer.cgRect(cr), to: docLayer)
            let maxShow = isDragging ? safeBounds : baseInDoc.insetBy(dx: -24 * invScale, dy: -24 * invScale).intersection(safeBounds)
            let shown = cDoc.intersection(maxShow)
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

        // 7. Live floating dimensions or shift badge while dragging (in PDF points from `activeInPage`).
        if isDragging {
            let label: String
            if let delta = shiftDelta {
                let sx = Int(delta.x.rounded())
                let sy = Int(delta.y.rounded())
                label = String(format: "%+d, %+d pt", sx, sy)
            } else {
                let pw = Int(activeInPage.width.rounded())
                let ph = Int(activeInPage.height.rounded())
                label = "\(pw) × \(ph) pt"
            }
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
