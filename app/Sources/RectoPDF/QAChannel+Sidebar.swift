import AppKit
import CryptoKit
import QuartzCore

/// The sidebar: tabs, contents, the palette, the panel and the reveal.
extension QAChannel {
    /// The sidebar verbs. Answers `nil` for a verb that isn't one of them, `true` when the verb ends as most do (the window laid out, then the report), `false` when it has already answered or failed.
    func qaSidebar(_ id: UInt64, _ verb: String, _ value: String, _ controller: MainWindowController?) -> Bool? {
        switch verb {
        case "compare_click":
            controller?.sidebar.compareClickRow(Int(value) ?? 0)
            return true
        case "click_row":
            if value == "note" {
                controller?.sidebar.clickNote()
            } else if value.hasPrefix("fold:") {
                controller?.sidebar.clickFold(Int(value.dropFirst(5)) ?? -1)
            } else if value.hasPrefix("save:") {
                controller?.sidebar.clickTabSave(Int(value.dropFirst(5)) ?? -1)
            } else {
                controller?.sidebar.clickRow(Int(value) ?? 0)
            }
            return true
        case "contents_scroll":
            controller?.sidebar.userScrollContents(toRow: Int(value) ?? 0)
            return true
        case "palette_type":
            // Rust has checked it's open, and says so in its words if not.
            guard let palette = controller?.sidebar.palette else { return false }
            palette.field.stringValue = value
            palette.typed(value)
            return true
        case "palette_key":
            guard let palette = controller?.sidebar.palette else { return false }
            // QA Return must carry Rust's bound row ID (`return:<id>`); bare `"return"` is ignored from QA (Astra M2 Round 4 #1).
            if value != "return" { palette.press(value) }
            return true
        case "panel":
            guard let sidebar = controller?.sidebar else { return fail(id, "The window is closed.") }
            if value == "text.color" {
                guard let panel = sidebar.panel else { return fail(id, "That isn't in the panel, or it isn't open.") }
                panel.toggleColorPopover()
                return true
            }
            if value == "toggle" {
                if !sidebar.moreButton.isHidden {
                    sidebar.moreButton.performClick(nil)
                } else if let close = sidebar.panel?.buttons["panel.toggle"] {
                    close.performClick(nil)
                } else {
                    sidebar.performAction?("panel.toggle")
                }
                return true
            }
            guard let button = sidebar.panel?.buttons[value] else { return fail(id, "That isn't in the panel, or it isn't open.") }
            button.performClick(nil)
            return true
        case "reveal":
            controller?.sidebar.revealRow(value == "none" ? nil : Int(value))
            return true
        case "sidebar_width":
            delegate.core.setSidebarWidth(width: Double(value) ?? 0)
            return true
        case "sidebar_tab":
            _ = delegate.core.act(action: .sidebarTab(pages: value == "pages"))
            return true
        case "thumb_click":
            let parts = value.split(separator: ":")
            let page = UInt32(parts.first ?? "0") ?? 0
            let shift = parts.contains("shift")
            let cmd = parts.contains("cmd")
            if let thumbs = controller?.sidebar.thumbnails {
                thumbs.qaClick(page: page, shift: shift, cmd: cmd)
            } else {
                _ = delegate.core.act(action: .thumbFocus(focused: true))
                _ = delegate.core.act(action: .thumbClick(page: page, shift: shift, cmd: cmd))
            }
            return true
        case "thumb_drag":
            _ = delegate.core.act(action: .thumbDragMove(tab: nil, mapVersion: nil, gap: UInt32(value) ?? 0))
            return true
        case "thumb_key":
            let parts = value.split(separator: ":")
            _ = delegate.core.act(action: .thumbKey(key: String(parts.first ?? ""), shift: parts.contains("shift")))
            return true
        case "thumb_context":
            let parts = value.split(separator: ":", maxSplits: 1)
            if parts.count == 2, let page = UInt32(parts[0]) {
                _ = delegate.core.act(action: .thumbContext(page: page, id: String(parts[1])))
            }
            return true
        case "thumb_drop_pdf":
            let parts = value.split(separator: ":", maxSplits: 1)
            if parts.count == 2, let gap = UInt32(parts[0]) {
                _ = delegate.core.act(action: .thumbDropPdf(path: String(parts[1]), gap: gap))
            }
            return true
        default:
            return nil
        }
    }

    /// This area's part of the report.
    func sidebarSection(controller: MainWindowController, reader: ReaderView) -> [String: Any] {
        let sidebar = controller.sidebar
        return [
            "sidebar_hidden": reader.sidebarHidden,
            "sidebar_visible": !sidebar.view.isHidden,
            "sidebar_width": sidebar.view.frame.width,
            "focus_view": delegate.core.focusView(),
            "sidebar_rows": sidebar.rowCount,
            "unsaved_tabs": sidebar.unsavedTabEntries,
            "reveal": sidebar.revealReport(),
            "contents": sidebar.contentsReport(),
            "palette": sidebar.palette.report(),
            "hover": sidebar.hoveredRow.map { $0 as Any } ?? NSNull(),
            "panel": sidebar.panelReport(),
            "page_editor": sidebar.thumbnails.report(),
        ]
    }
}
