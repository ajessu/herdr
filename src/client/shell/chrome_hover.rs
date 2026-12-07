//! Fork: hover for the zellij-style tab bar and sidebar.
//!
//! Only the pointer's cell is kept. Each compose looks it up in the hits it
//! just recorded, so a hover never outlives the layout it was found in. The
//! focused tab, space and agent already stand out and are left alone.

use super::sidebar_chrome::{zellij, SidebarJump};
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// A tab tile: its colour moves to the hover colour, wedges included.
    Tile,
    /// A sidebar row or a small button: the hover colour fills it.
    Fill,
}

impl ClientShellState {
    /// What the pointer lights up in the current hits.
    fn chrome_hover_target(&self) -> Option<(Rect, Look)> {
        let point = self.chrome_hover_point?;
        if !self.config.mouse_capture
            || self.overlay.is_some()
            || self.chrome_drag.is_some()
            || self.mode == ClientShellMode::Navigate
            || self.outer_focused == Some(false)
            || self.mobile_layout_active()
        {
            return None;
        }
        let snapshot = self.snapshot.as_deref()?;
        let at = |rect: Rect| contains(rect, point);
        if self.config.tab_style == crate::config::TabStyleConfig::Zellij {
            if let Some((rect, tab_id)) = self.hits.tabs.iter().find(|(rect, _)| at(*rect)) {
                let focused = snapshot.focused_tab_id.as_deref() == Some(tab_id.as_str());
                return (!focused).then_some((*rect, Look::Tile));
            }
            for rect in [self.hits.tab_scroll_left, self.hits.tab_scroll_right] {
                if at(rect) {
                    return Some((rect, Look::Tile));
                }
            }
            if at(self.hits.new_tab) {
                return Some((self.hits.new_tab, Look::Fill));
            }
        }
        if !zellij(&self.config) {
            return None;
        }
        // Badges sit over rows, so they go first, as for clicks. The back and
        // forward buttons have their own hover.
        if let Some((rect, jump)) = self
            .hits
            .sidebar_overflow
            .iter()
            .find(|(rect, _)| at(*rect))
        {
            return (!matches!(jump, SidebarJump::Back | SidebarJump::Forward))
                .then_some((*rect, Look::Fill));
        }
        if let Some(hit) = self.hits.workspaces.iter().find(|hit| at(hit.rect)) {
            let focused = hit.endpoint_id == self.active_endpoint_id
                && snapshot
                    .workspaces
                    .iter()
                    .any(|ws| ws.focused && ws.workspace_id == hit.workspace_id);
            return (!focused).then_some((hit.rect, Look::Fill));
        }
        if let Some((rect, pane_id)) = self.hits.agents.iter().find(|(rect, _)| at(*rect)) {
            let focused = snapshot
                .agents
                .iter()
                .any(|agent| agent.focused && &agent.pane_id == pane_id);
            return (!focused).then_some((*rect, Look::Fill));
        }
        self.hits
            .endpoint_agents
            .iter()
            .map(|(rect, _, _)| *rect)
            .chain([self.hits.new_workspace])
            .find(|rect| at(*rect))
            .map(|rect| (rect, Look::Fill))
    }

    /// Keeps the pointer's cell and repaints when what it lights up changes.
    pub(super) fn update_chrome_hover(
        &mut self,
        point: (u16, u16),
        outcome: &mut ClientShellInput,
    ) {
        self.chrome_hover_point = Some(point);
        let target = self.chrome_hover_target().map(|(rect, _)| rect);
        if self.chrome_hover != target {
            self.chrome_hover = target;
            outcome.repaint = true;
        }
    }

    /// The window lost focus, so the pointer may have left it.
    pub(super) fn clear_chrome_hover(&mut self) -> bool {
        self.chrome_hover_point = None;
        self.chrome_hover.take().is_some()
    }

    /// Paints the hover and returns what it lit, for `chrome_hover`.
    pub(super) fn paint_chrome_hover(&self, buffer: &mut Buffer) -> Option<Rect> {
        let (target, look) = self.chrome_hover_target()?;
        let palette = &self.config.palette;
        let rect = target.intersection(buffer.area);
        match look {
            Look::Fill => buffer.set_style(rect, Style::default().bg(palette.surface1)),
            Look::Tile => {
                let base = buffer.cell((rect.x + rect.width / 2, rect.y))?.bg;
                // Alternating tiles can already be surface1.
                let hover = if base == palette.surface1 {
                    palette.surface0
                } else {
                    palette.surface1
                };
                for position in rect.positions() {
                    let Some(cell) = buffer.cell_mut(position) else {
                        continue;
                    };
                    if cell.bg == base {
                        cell.bg = hover;
                    }
                    // The wedges draw the tile in their foreground.
                    if cell.fg == base {
                        cell.fg = hover;
                    } else if cell.fg == palette.overlay1 {
                        cell.fg = palette.text;
                    }
                }
            }
        }
        Some(target)
    }
}
