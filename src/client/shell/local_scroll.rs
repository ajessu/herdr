//! Fork: client-side pane scrolling.
//!
//! The client keeps a row cache per pane (see `scroll_cache`) and scrolls a
//! pane's history from it without a server round trip. Scroll position here is
//! client presentation state: while a pane is scrolled locally, the server stays
//! at its live bottom, so live output keeps arriving and feeds the cache. Only
//! when the cache can't serve the requested rows does the wheel fall back to the
//! server's scroll path.
//!
//! Design, history, measurements and open items: `fork/local-scroll/README.md`.

use std::collections::HashMap;

use ratatui::layout::Rect;

use super::app_scroll::AppScrollModel;
use super::scroll_cache::{CachedRow, CaptureOutcome, PaneRowCache, ViewportScroll};
use super::state::{ClientShellInput, ClientShellState, PaneHit};
use crate::protocol::{
    ClientKeyKind, ClientMessage, ClientPaneInputEvent, FrameData, PaneSurfaceFrame,
    PaneSurfacePane,
};

#[derive(Debug, Default)]
pub(crate) struct LocalScrollState {
    boot_id: Option<String>,
    panes: HashMap<String, PaneLocalScroll>,
    /// Panes whose app takes the mouse: predicted scrolling, keyed by pane.
    apps: HashMap<String, AppPane>,
}

#[derive(Debug, Default)]
struct AppPane {
    model: AppScrollModel,
    observed_revision: Option<u64>,
}

#[derive(Debug, Default)]
struct PaneLocalScroll {
    cache: PaneRowCache,
    captured_revision: Option<u64>,
    /// Line number of the top visible row while scrolled locally.
    view_top_line: Option<u64>,
    /// The server was asked to scroll to this view. The cached view keeps
    /// painting until the server's own scrolled surface takes over.
    handoff: bool,
    /// Live bottom line when the local view opened, to count new lines below.
    view_opened_bottom: u64,
}

impl PaneLocalScroll {
    /// Rows the local view sits above the live bottom, if it is still servable.
    fn view_offset(&self) -> Option<u64> {
        let top = self.view_top_line?;
        let height = self.cache.height() as u64;
        let top_from_bottom = self.cache.bottom_line().checked_sub(top)?;
        let offset = top_from_bottom.checked_sub(height.checked_sub(1)?)?;
        (offset > 0 && self.cache.has_rows(offset, height)).then_some(offset)
    }

    fn set_view_offset(&mut self, offset: u64) {
        if self.view_top_line.is_none() {
            self.view_opened_bottom = self.cache.bottom_line();
        }
        self.handoff = false;
        let height = self.cache.height() as u64;
        self.view_top_line = (offset > 0)
            .then(|| {
                self.cache
                    .bottom_line()
                    .checked_sub(offset + height.saturating_sub(1))
            })
            .flatten();
    }
}

/// Scroll metrics as the server reports them for one pane.
fn pane_scroll(pane: &PaneSurfacePane) -> Option<ViewportScroll> {
    pane.scroll.map(|scroll| ViewportScroll {
        offset_from_bottom: scroll.offset_from_bottom,
        max_offset_from_bottom: scroll.max_offset_from_bottom,
    })
}

fn inner_rows(
    frame: &FrameData,
    rect: crate::protocol::SurfaceRect,
) -> Vec<&[crate::protocol::CellData]> {
    let width = usize::from(frame.width);
    (rect.y..rect.y.saturating_add(rect.height))
        .filter_map(|y| {
            let start = usize::from(y) * width + usize::from(rect.x);
            frame.cells.get(start..start + usize::from(rect.width))
        })
        .collect()
}

impl LocalScrollState {
    /// Records every pane whose content changed since its last capture.
    pub(crate) fn capture(&mut self, surface: &PaneSurfaceFrame) {
        if self.boot_id.as_deref() != Some(surface.boot_id.as_str()) {
            self.panes.clear();
            self.apps.clear();
            self.boot_id = Some(surface.boot_id.clone());
        }
        let now = std::time::Instant::now();
        for pane in &surface.panes {
            if pane.mouse_reporting {
                let app = self.apps.entry(pane.pane_id.clone()).or_default();
                if app.observed_revision != Some(pane.content_revision) {
                    let rows = inner_rows(&surface.frame, pane.inner_rect);
                    if rows.len() == usize::from(pane.inner_rect.height) {
                        app.observed_revision = Some(pane.content_revision);
                        let rows = rows
                            .iter()
                            .map(|row| CachedRow::from_cells(row, &surface.frame.hyperlinks))
                            .collect();
                        app.model.observe(rows, now);
                    }
                }
            } else {
                self.apps.remove(&pane.pane_id);
            }
            let Some(scroll) = pane_scroll(pane) else {
                continue;
            };
            let entry = self.panes.entry(pane.pane_id.clone()).or_default();
            if pane.alternate_screen_active {
                entry.view_top_line = None;
                continue;
            }
            if entry.captured_revision == Some(pane.content_revision) {
                continue;
            }
            let rows = inner_rows(&surface.frame, pane.inner_rect);
            if rows.len() != usize::from(pane.inner_rect.height) {
                continue;
            }
            entry.captured_revision = Some(pane.content_revision);
            let seeded = entry
                .cache
                .capture(&rows, &surface.frame.hyperlinks, scroll)
                == CaptureOutcome::Seeded;
            if seeded {
                tracing::debug!(
                    pane_id = %pane.pane_id,
                    offset = scroll.offset_from_bottom,
                    max = scroll.max_offset_from_bottom,
                    rows = rows.len(),
                    "local scroll cache reseeded"
                );
            }
            if seeded || (entry.handoff && scroll.offset_from_bottom != 0) {
                entry.view_top_line = None;
                entry.handoff = false;
            }
        }
    }

    pub(crate) fn view_offset(&self, pane_id: &str) -> Option<u64> {
        self.panes.get(pane_id)?.view_offset()
    }

    pub(crate) fn any_view(&self) -> bool {
        let now = std::time::Instant::now();
        self.panes.values().any(|pane| pane.view_offset().is_some())
            || self.apps.values().any(|app| app.model.is_predicting(now))
    }

    /// Forgets predicted ticks for a pane whose app may move its content
    /// elsewhere (typing, clicks).
    fn clear_app_pending(&mut self, pane_id: &str) {
        if let Some(app) = self.apps.get_mut(pane_id) {
            app.model.clear_pending();
        }
    }

    pub(crate) fn exit(&mut self, pane_id: &str) -> bool {
        let Some(pane) = self.panes.get_mut(pane_id) else {
            return false;
        };
        pane.handoff = false;
        pane.view_top_line.take().is_some()
    }

    fn begin_handoff(&mut self, pane_id: &str) {
        if let Some(pane) = self.panes.get_mut(pane_id) {
            pane.handoff = pane.view_top_line.is_some();
        }
    }

    /// Ends handoffs whose server scroll request has settled without a scrolled
    /// surface (for example the server clamped it to the bottom).
    fn settle_handoffs(&mut self, pending: impl Fn(&str) -> bool) {
        for (pane_id, pane) in &mut self.panes {
            if pane.handoff && !pending(pane_id) {
                pane.handoff = false;
                pane.view_top_line = None;
            }
        }
    }
}

impl ClientShellState {
    /// Records rows from the committed pane surface into the local caches.
    pub(super) fn capture_local_scroll_rows(&mut self) {
        if !self.config.local_scroll {
            return;
        }
        if let Some(surface) = self.pane_surface.as_ref() {
            self.local_scroll.capture(surface);
        }
        let targets = &self.pane_scroll_targets;
        self.local_scroll
            .settle_handoffs(|pane_id| targets.contains_key(pane_id));
    }

    /// The server's scroll path takes over `pane_id`; a local view stays painted
    /// until the server shows the same rows.
    pub(super) fn begin_local_scroll_handoff(&mut self, pane_id: &str) {
        self.local_scroll.begin_handoff(pane_id);
    }

    /// Before an action that reads the server's view of a pane (selection, link
    /// activation, copy mode), moves the server to the locally shown rows.
    pub(super) fn handoff_local_scroll(&mut self, pane_id: &str, outcome: &mut ClientShellInput) {
        self.local_scroll.clear_app_pending(pane_id);
        if let Some(offset) = self.local_scroll.view_offset(pane_id) {
            let offset = usize::try_from(offset).unwrap_or(usize::MAX);
            self.push_pane_scroll_offset(pane_id.to_owned(), offset, outcome);
        }
    }

    /// Typing, pasting, or committing text into a pane returns it to its live
    /// view, as a terminal snaps to the bottom on input.
    pub(super) fn exit_local_scroll_on_typing(&mut self, outcome: &mut ClientShellInput) {
        let typed: Vec<String> = outcome
            .requests
            .iter()
            .filter_map(|request| match request {
                ClientMessage::ClientShellPaneInput { pane_id, events }
                    if events.iter().any(|event| {
                        !matches!(
                            event,
                            ClientPaneInputEvent::Mouse { .. }
                                | ClientPaneInputEvent::Key {
                                    kind: ClientKeyKind::Release,
                                    ..
                                }
                        )
                    }) =>
                {
                    Some(pane_id.clone())
                }
                _ => None,
            })
            .collect();
        for pane_id in typed {
            self.local_scroll.clear_app_pending(&pane_id);
            outcome.repaint |= self.exit_local_scroll(&pane_id);
        }
    }

    /// Leaves local scroll for `pane_id`. Returns whether a local view was open.
    pub(super) fn exit_local_scroll(&mut self, pane_id: &str) -> bool {
        self.local_scroll.exit(pane_id)
    }

    /// Records a wheel tick sent to an app that takes the mouse, so the client
    /// can draw where the app is about to scroll before its frame arrives.
    pub(super) fn app_scroll_wheel(
        &mut self,
        hit: &PaneHit,
        up: bool,
        outcome: &mut ClientShellInput,
    ) {
        if !self.config.local_scroll || !hit.mouse_reporting {
            return;
        }
        let now = std::time::Instant::now();
        if let Some(app) = self.local_scroll.apps.get_mut(&hit.pane_id) {
            app.model.wheel(up, now);
            let predicting = app.model.is_predicting(now);
            tracing::debug!(pane_id = %hit.pane_id, up, predicting, "app scroll wheel");
            outcome.repaint |= predicting;
        }
    }

    /// Handles a wheel step over a pane locally when the cache can serve it.
    /// Returns `false` when the caller should use the server path instead.
    pub(super) fn local_scroll_wheel(
        &mut self,
        hit: &PaneHit,
        up: bool,
        outcome: &mut ClientShellInput,
    ) -> bool {
        if !self.config.local_scroll || hit.popup || hit.mouse_reporting || self.copy_mode.is_some()
        {
            tracing::debug!(
                pane_id = %hit.pane_id,
                enabled = self.config.local_scroll,
                mouse_reporting = hit.mouse_reporting,
                copy_mode = self.copy_mode.is_some(),
                "local scroll skipped"
            );
            return false;
        }
        // The surface carries the server's position; hits present the local one.
        let Some(surface_pane) = self.pane_surface.as_ref().and_then(|surface| {
            surface
                .panes
                .iter()
                .find(|pane| pane.pane_id == hit.pane_id)
        }) else {
            return false;
        };
        if surface_pane.alternate_screen_active {
            tracing::debug!(pane_id = %hit.pane_id, "local scroll skipped: alternate screen");
            return false;
        }
        let Some(server) = surface_pane.scroll else {
            return false;
        };
        let Some(pane) = self.local_scroll.panes.get_mut(&hit.pane_id) else {
            return false;
        };
        let lines = self.config.mouse_scroll_lines.max(1) as u64;
        let server_offset = server.offset_from_bottom;
        let current = pane.view_offset().unwrap_or(server_offset);
        let max = server.max_offset_from_bottom;
        let next = if up {
            current.saturating_add(lines).min(max)
        } else {
            current.saturating_sub(lines)
        };
        if next == current {
            return true;
        }
        let height = pane.cache.height() as u64;
        let servable = |offset: u64| offset == 0 || pane.cache.has_rows(offset, height);
        // Local first: move as far toward `next` as cached rows allow.
        let reachable = if up {
            (current + 1..=next).rev().find(|offset| servable(*offset))
        } else {
            (next..current).find(|offset| servable(*offset))
        };
        tracing::debug!(
            pane_id = %hit.pane_id,
            up,
            current,
            next,
            ?reachable,
            server_offset,
            max,
            height,
            depth = pane.cache.contiguous_depth(),
            "local scroll wheel"
        );
        let Some(next) = reachable else {
            // Already at the edge of the cached rows: the server scrolls to the
            // exact target and its rows fill the cache. The cached view stays up
            // until the server's view arrives.
            let next = usize::try_from(next).unwrap_or(usize::MAX);
            self.push_pane_scroll_offset(hit.pane_id.clone(), next, outcome);
            outcome.repaint = true;
            return true;
        };
        if server_offset != 0 {
            // Keep the server live so output keeps feeding the cache.
            self.push_pane_scroll_offset(hit.pane_id.clone(), 0, outcome);
        }
        if let Some(pane) = self.local_scroll.panes.get_mut(&hit.pane_id) {
            pane.set_view_offset(next);
        }
        outcome.repaint = true;
        true
    }

    /// Paints locally scrolled panes over the blitted server surface.
    pub(super) fn paint_local_scroll(&self, frame: &mut FrameData, origin: Rect) {
        let Some(surface) = self.pane_surface.as_ref() else {
            return;
        };
        let now = std::time::Instant::now();
        for pane in &surface.panes {
            let inner = Rect::new(
                origin.x.saturating_add(pane.inner_rect.x),
                origin.y.saturating_add(pane.inner_rect.y),
                pane.inner_rect.width,
                pane.inner_rect.height,
            );
            if let Some(app) = self.local_scroll.apps.get(&pane.pane_id) {
                if let Some((start, rows)) = app.model.prediction(now) {
                    for (index, row) in rows.into_iter().enumerate() {
                        let y = inner.y + u16::try_from(start + index).unwrap_or(u16::MAX);
                        if y < inner.bottom() {
                            paint_row(frame, row, inner.x, y, inner.width);
                        }
                    }
                    self.paint_scroll_badge(frame, inner, "predicted");
                }
                continue;
            }
            let Some(state) = self.local_scroll.panes.get(&pane.pane_id) else {
                continue;
            };
            let Some(offset) = state.view_offset() else {
                continue;
            };
            paint_rows(frame, &state.cache, offset, inner);
            let label = if state.handoff {
                format!("↑{offset} server…")
            } else {
                match state
                    .cache
                    .bottom_line()
                    .saturating_sub(state.view_opened_bottom)
                {
                    0 => format!("↑{offset} local"),
                    new => format!("↑{offset} local · {new} new"),
                }
            };
            self.paint_scroll_badge(frame, inner, &label);
            if frame.cursor.as_ref().is_some_and(|cursor| {
                cursor.x >= inner.x
                    && cursor.x < inner.right()
                    && cursor.y >= inner.y
                    && cursor.y < inner.bottom()
            }) {
                frame.cursor = None;
            }
            if let (Some(track), Some(scroll)) = (pane.scrollbar_rect, pane.scroll) {
                let track = Rect::new(
                    origin.x.saturating_add(track.x),
                    origin.y.saturating_add(track.y),
                    track.width,
                    track.height,
                );
                let metrics = crate::pane::ScrollMetrics {
                    offset_from_bottom: usize::try_from(offset).unwrap_or(usize::MAX),
                    max_offset_from_bottom: usize::try_from(scroll.max_offset_from_bottom)
                        .unwrap_or(usize::MAX),
                    viewport_rows: usize::try_from(scroll.viewport_rows).unwrap_or(usize::MAX),
                };
                self.paint_local_scrollbar(frame, metrics, track, pane.focused);
            }
        }
    }

    /// A small label in the pane's top-right corner saying how it is scrolled.
    fn paint_scroll_badge(&self, frame: &mut FrameData, inner: Rect, label: &str) {
        let text = format!(" {label} ");
        let width =
            u16::try_from(unicode_width::UnicodeWidthStr::width(text.as_str())).unwrap_or(u16::MAX);
        // Narrow panes keep their content readable instead.
        if inner.height == 0 || inner.width < width.saturating_add(10) {
            return;
        }
        let area = Rect::new(inner.right() - width, inner.y, width, 1);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        let style = ratatui::style::Style::default()
            .fg(self.config.palette.text)
            .bg(self.config.palette.surface1);
        buffer.set_stringn(area.x, area.y, &text, usize::from(width), style);
        for x in area.left()..area.right() {
            let index = usize::from(area.y) * usize::from(frame.width) + usize::from(x);
            if let Some(cell) = frame.cells.get_mut(index) {
                *cell = crate::protocol::CellData::from_ratatui_cell(&buffer[(x, area.y)]);
            }
        }
    }

    fn paint_local_scrollbar(
        &self,
        frame: &mut FrameData,
        metrics: crate::pane::ScrollMetrics,
        track: Rect,
        focused: bool,
    ) {
        let mut buffer = ratatui::buffer::Buffer::empty(track);
        crate::ui::render_pane_scrollbar_buffer(
            &mut buffer,
            metrics,
            track,
            &self.config.palette,
            focused,
        );
        for y in track.top()..track.bottom() {
            for x in track.left()..track.right() {
                let index = usize::from(y) * usize::from(frame.width) + usize::from(x);
                if let Some(cell) = frame.cells.get_mut(index) {
                    *cell = crate::protocol::CellData::from_ratatui_cell(&buffer[(x, y)]);
                }
            }
        }
    }
}

/// Writes the cached rows for a view `offset` rows above the live bottom.
fn paint_rows(frame: &mut FrameData, cache: &PaneRowCache, offset: u64, inner: Rect) {
    let height = u64::from(inner.height);
    for row_index in 0..inner.height {
        let from_bottom = offset + (height - 1 - u64::from(row_index));
        if let Some(row) = cache.row(from_bottom) {
            paint_row(frame, row, inner.x, inner.y + row_index, inner.width);
        }
    }
}

/// Writes one cached row at `(x, y)`, up to `width` cells.
fn paint_row(frame: &mut FrameData, row: &CachedRow, x: u16, y: u16, width: u16) {
    for col in 0..width {
        let index = usize::from(y) * usize::from(frame.width) + usize::from(x + col);
        let Some(target) = frame.cells.get_mut(index) else {
            continue;
        };
        let Some(source) = row.cell(usize::from(col)) else {
            continue;
        };
        *target = source.clone();
        target.hyperlink = source
            .hyperlink
            .and_then(|link| row.link(link))
            .map(|uri| intern_link(&mut frame.hyperlinks, uri));
    }
}

fn intern_link(links: &mut Vec<String>, uri: &str) -> u32 {
    let index = links
        .iter()
        .position(|link| link == uri)
        .unwrap_or_else(|| {
            links.push(uri.to_owned());
            links.len() - 1
        });
    u32::try_from(index).unwrap_or(u32::MAX)
}
