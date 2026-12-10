//! Client-side cache of pane rows, so the client can scroll a pane's history
//! without a server round trip.
//!
//! Rows are keyed by an absolute line number. The bottom row of the live screen
//! is `bottom_line`; new output only advances `bottom_line`, so a row's key
//! never changes once it is stored. Each captured viewport is placed relative to
//! the bottom using the server's scroll metrics, and the number of lines
//! appended between captures comes from the growth of `max_offset_from_bottom`
//! when the server reports it, or from matching row fingerprints when it can't
//! (for example once scrollback is full and old lines are pruned). When neither
//! explains the change, the cache is reseeded rather than guessing.
//!
//! Design, history, measurements and open items: `fork/local-scroll/README.md`.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

use crate::protocol::CellData;

/// Upper bound on cached rows per pane. Rows are stored trimmed, so typical
/// output costs far less than `width` cells per row.
pub(crate) const DEFAULT_MAX_ROWS: usize = 5_000;

/// Starting bottom line, far from zero so line arithmetic never underflows.
const ORIGIN: u64 = 1 << 40;

/// Bottom rows that full-screen agents (prompt boxes, status lines) redraw in
/// place. Shift inference ignores them.
const MAX_TAIL_ROWS: usize = 8;

/// One cached terminal row: trimmed cells, a trailing fill cell that reproduces
/// the trimmed tail, and the row's hyperlink targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedRow {
    cells: Vec<CellData>,
    fill: Option<CellData>,
    width: usize,
    /// Hyperlink targets referenced by `cells[..].hyperlink`, indexed locally.
    links: Vec<String>,
    hash: u64,
    blank: bool,
}

fn blank_symbol(symbol: &str) -> bool {
    symbol.is_empty() || symbol == " "
}

impl CachedRow {
    pub(crate) fn from_cells(cells: &[CellData], hyperlinks: &[String]) -> Self {
        let mut links: Vec<String> = Vec::new();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let mut stored: Vec<CellData> = Vec::with_capacity(cells.len());
        let mut blank = true;
        for cell in cells {
            let target = cell
                .hyperlink
                .and_then(|index| hyperlinks.get(usize::try_from(index).ok()?));
            cell.symbol.hash(&mut hasher);
            (cell.fg, cell.bg, cell.modifier, cell.skip).hash(&mut hasher);
            target.hash(&mut hasher);
            blank &= blank_symbol(&cell.symbol);
            let mut cell = cell.clone();
            cell.hyperlink = target.map(|target| {
                let index = links
                    .iter()
                    .position(|link| link == target)
                    .unwrap_or_else(|| {
                        links.push(target.clone());
                        links.len() - 1
                    });
                u32::try_from(index).unwrap_or(u32::MAX)
            });
            stored.push(cell);
        }
        let fill = stored
            .last()
            .filter(|last| blank_symbol(&last.symbol) && last.hyperlink.is_none())
            .cloned();
        if let Some(fill) = &fill {
            while stored.last() == Some(fill) {
                stored.pop();
            }
        }
        stored.shrink_to_fit();
        Self {
            cells: stored,
            fill,
            width: cells.len(),
            links,
            hash: hasher.finish(),
            blank,
        }
    }

    /// The cell at column `x`, reproducing trimmed trailing cells.
    pub(crate) fn cell(&self, x: usize) -> Option<&CellData> {
        if x >= self.width {
            return None;
        }
        self.cells.get(x).or(self.fill.as_ref())
    }

    pub(crate) fn width(&self) -> usize {
        self.width
    }

    /// Fingerprint of the row's cells, styles and links.
    pub(crate) fn fingerprint(&self) -> u64 {
        self.hash
    }

    pub(crate) fn is_blank(&self) -> bool {
        self.blank
    }

    /// Hyperlink target for a cell's row-local `hyperlink` index.
    pub(crate) fn link(&self, index: u32) -> Option<&str> {
        self.links
            .get(usize::try_from(index).ok()?)
            .map(String::as_str)
    }
}

/// The server's scroll position for a captured viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewportScroll {
    pub offset_from_bottom: u64,
    pub max_offset_from_bottom: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureOutcome {
    /// The cache started over from this viewport.
    Seeded,
    /// This many lines were appended since the previous capture.
    Appended(u64),
}

#[derive(Debug)]
struct LastCapture {
    hashes: Vec<u64>,
    blank: Vec<bool>,
    scroll: ViewportScroll,
}

#[derive(Debug)]
pub(crate) struct PaneRowCache {
    width: usize,
    height: usize,
    bottom_line: u64,
    rows: BTreeMap<u64, CachedRow>,
    last: Option<LastCapture>,
    max_rows: usize,
}

impl Default for PaneRowCache {
    fn default() -> Self {
        Self::with_max_rows(DEFAULT_MAX_ROWS)
    }
}

impl PaneRowCache {
    pub(crate) fn with_max_rows(max_rows: usize) -> Self {
        Self {
            width: 0,
            height: 0,
            bottom_line: ORIGIN,
            rows: BTreeMap::new(),
            last: None,
            max_rows: max_rows.max(1),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.rows.clear();
        self.last = None;
        self.bottom_line = ORIGIN;
        self.width = 0;
        self.height = 0;
    }

    /// Line number of the live screen's bottom row.
    pub(crate) fn bottom_line(&self) -> u64 {
        self.bottom_line
    }

    pub(crate) fn height(&self) -> usize {
        self.height
    }

    /// The row `from_bottom` rows above the live screen's bottom row.
    pub(crate) fn row(&self, from_bottom: u64) -> Option<&CachedRow> {
        self.rows.get(&self.bottom_line.checked_sub(from_bottom)?)
    }

    /// Whether every row from `from_bottom` up through `count` rows is cached,
    /// so a view there can be drawn entirely from the cache.
    pub(crate) fn has_rows(&self, from_bottom: u64, count: u64) -> bool {
        let Some(bottom) = self.bottom_line.checked_sub(from_bottom) else {
            return false;
        };
        let Some(top) = bottom.checked_sub(count.saturating_sub(1)) else {
            return false;
        };
        count > 0 && self.rows.range(top..=bottom).count() as u64 == count
    }

    /// Rows cached without a gap, counting up from the live bottom row.
    pub(crate) fn contiguous_depth(&self) -> u64 {
        let mut depth = 0u64;
        for (line, _) in self.rows.range(..=self.bottom_line).rev() {
            if *line != self.bottom_line - depth {
                break;
            }
            depth += 1;
        }
        depth
    }

    /// Records one viewport of `rows` (top to bottom) shown at `scroll`.
    pub(crate) fn capture(
        &mut self,
        rows: &[&[CellData]],
        hyperlinks: &[String],
        scroll: ViewportScroll,
    ) -> CaptureOutcome {
        let height = rows.len();
        let width = rows.first().map_or(0, |row| row.len());
        let cached: Vec<CachedRow> = rows
            .iter()
            .map(|row| CachedRow::from_cells(row, hyperlinks))
            .collect();
        let appended = if height == 0 || width != self.width || height != self.height {
            None
        } else {
            self.last
                .as_ref()
                .and_then(|last| appended_since(last, &cached, scroll))
        };
        let outcome = match appended {
            Some(lines) => {
                self.bottom_line = self.bottom_line.saturating_add(lines);
                if scroll.offset_from_bottom > 0 && self.misaligned(&cached, scroll) {
                    self.reseed(width, height);
                    CaptureOutcome::Seeded
                } else {
                    CaptureOutcome::Appended(lines)
                }
            }
            None => {
                self.reseed(width, height);
                CaptureOutcome::Seeded
            }
        };
        self.last = Some(LastCapture {
            hashes: cached.iter().map(|row| row.hash).collect(),
            blank: cached.iter().map(|row| row.blank).collect(),
            scroll,
        });
        let top = self.top_line(height, scroll);
        for (index, row) in cached.into_iter().enumerate() {
            if let Some(top) = top {
                self.rows.insert(top + index as u64, row);
            }
        }
        while self.rows.len() > self.max_rows {
            self.rows.pop_first();
        }
        outcome
    }

    fn reseed(&mut self, width: usize, height: usize) {
        self.reset();
        self.width = width;
        self.height = height;
    }

    fn top_line(&self, height: usize, scroll: ViewportScroll) -> Option<u64> {
        self.bottom_line
            .checked_sub(scroll.offset_from_bottom)?
            .checked_sub(height.saturating_sub(1) as u64)
    }

    /// Whether a scrolled viewport disagrees with most cached history it
    /// overlaps: the line arithmetic drifted, so the cache can't be trusted.
    fn misaligned(&self, rows: &[CachedRow], scroll: ViewportScroll) -> bool {
        let Some(top) = self.top_line(rows.len(), scroll) else {
            return true;
        };
        let (mut compared, mut differing) = (0usize, 0usize);
        for (index, row) in rows.iter().enumerate() {
            if row.blank {
                continue;
            }
            if let Some(existing) = self.rows.get(&(top + index as u64)) {
                compared += 1;
                differing += usize::from(existing.hash != row.hash);
            }
        }
        differing * 2 > compared
    }
}

/// Lines appended between `last` and a new viewport, or `None` when the change
/// can't be explained confidently.
fn appended_since(last: &LastCapture, rows: &[CachedRow], scroll: ViewportScroll) -> Option<u64> {
    let grown =
        i128::from(scroll.max_offset_from_bottom) - i128::from(last.scroll.max_offset_from_bottom);
    let both_live = last.scroll.offset_from_bottom == 0 && scroll.offset_from_bottom == 0;
    if !both_live {
        // A scrolled viewport is pinned, so only scrollback growth tells us how
        // much output arrived.
        return u64::try_from(grown).ok();
    }
    let height = rows.len();
    let region = height - tail_rows(height);
    if grown > 0 {
        // The server's count is trusted unless the rows contradict it.
        let grown = u64::try_from(grown).ok()?;
        if grown >= region as u64 {
            return Some(grown);
        }
        let (matched, differing) = shift_counts(last, rows, grown as usize, region);
        if differing * 8 <= matched {
            return Some(grown);
        }
    }
    infer_shift(last, rows, region)
}

fn tail_rows(height: usize) -> usize {
    (height / 4).min(MAX_TAIL_ROWS)
}

/// How well shifting the previous viewport up by `shift` rows explains the new
/// one over the top `region` rows: the number of matching non-blank rows, or
/// `None` when too many rows disagree.
fn shift_score(
    last: &LastCapture,
    rows: &[CachedRow],
    shift: usize,
    region: usize,
) -> Option<usize> {
    let (matched, differing) = shift_counts(last, rows, shift, region);
    (matched >= 2 && differing * 8 <= matched).then_some(matched)
}

/// Non-blank rows that match and differ when the previous viewport is shifted
/// up by `shift` rows, over the top `region` rows.
fn shift_counts(
    last: &LastCapture,
    rows: &[CachedRow],
    shift: usize,
    region: usize,
) -> (usize, usize) {
    let (mut matched, mut differing) = (0usize, 0usize);
    for (index, row) in rows.iter().enumerate().take(region.saturating_sub(shift)) {
        let previous = index + shift;
        let both_blank = row.blank && last.blank[previous];
        if both_blank {
            continue;
        }
        if row.hash == last.hashes[previous] {
            matched += 1;
        } else {
            differing += 1;
        }
    }
    (matched, differing)
}

fn infer_shift(last: &LastCapture, rows: &[CachedRow], region: usize) -> Option<u64> {
    let mut best: Option<(usize, usize)> = None;
    for shift in 0..region {
        if let Some(score) = shift_score(last, rows, shift, region) {
            if best.is_none_or(|(_, best_score)| score > best_score) {
                best = Some((shift, score));
            }
        }
    }
    if best.is_none()
        && rows
            .iter()
            .zip(&last.hashes)
            .all(|(row, hash)| row.hash == *hash)
    {
        return Some(0);
    }
    best.map(|(shift, _)| shift as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 12;

    fn cell(symbol: &str) -> CellData {
        CellData {
            symbol: symbol.into(),
            fg: 0,
            bg: 0,
            modifier: 0,
            skip: false,
            hyperlink: None,
        }
    }

    fn line(text: &str) -> Vec<CellData> {
        let mut cells: Vec<CellData> = text.chars().map(|c| cell(&c.to_string())).collect();
        cells.resize_with(WIDTH, || cell(" "));
        cells
    }

    fn text(row: &CachedRow) -> String {
        (0..row.width())
            .filter_map(|x| row.cell(x))
            .map(|cell| cell.symbol.as_str())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    /// Output lines `first..first + height` as a viewport, with `tail` replacing
    /// the bottom rows (an agent's in-place prompt box).
    fn screen(first: usize, height: usize, tail: &[&str]) -> Vec<Vec<CellData>> {
        let body = height - tail.len();
        (first..first + body)
            .map(|n| line(&format!("line {n}")))
            .chain(tail.iter().map(|t| line(t)))
            .collect()
    }

    fn capture(
        cache: &mut PaneRowCache,
        rows: &[Vec<CellData>],
        offset: u64,
        max: u64,
    ) -> CaptureOutcome {
        let rows: Vec<&[CellData]> = rows.iter().map(Vec::as_slice).collect();
        cache.capture(
            &rows,
            &[],
            ViewportScroll {
                offset_from_bottom: offset,
                max_offset_from_bottom: max,
            },
        )
    }

    fn history(cache: &PaneRowCache) -> Vec<String> {
        let depth = cache.contiguous_depth();
        (0..depth)
            .rev()
            .filter_map(|from_bottom| cache.row(from_bottom))
            .map(text)
            .collect()
    }

    #[test]
    fn rows_round_trip_through_trimming_and_hyperlinks() {
        let mut cells = line("ab");
        cells[1].hyperlink = Some(1);
        let links = vec!["https://unused".to_owned(), "https://x".to_owned()];
        let row = CachedRow::from_cells(&cells, &links);
        assert_eq!(row.cells.len(), 2, "trailing blanks are trimmed");
        assert_eq!(row.width(), WIDTH);
        for (x, original) in cells.iter().enumerate() {
            let cached = row.cell(x).expect("cell inside width");
            assert_eq!(cached.symbol, original.symbol);
        }
        assert_eq!(row.cell(WIDTH), None);
        let index = row
            .cell(1)
            .and_then(|cell| cell.hyperlink)
            .expect("link kept");
        assert_eq!(row.link(index), Some("https://x"));
    }

    #[test]
    fn growing_scrollback_advances_by_the_reported_lines() {
        let mut cache = PaneRowCache::default();
        assert_eq!(
            capture(&mut cache, &screen(0, 8, &[]), 0, 0),
            CaptureOutcome::Seeded
        );
        assert_eq!(
            capture(&mut cache, &screen(3, 8, &[]), 0, 3),
            CaptureOutcome::Appended(3)
        );
        let expected: Vec<String> = (0..11).map(|n| format!("line {n}")).collect();
        assert_eq!(history(&cache), expected);
    }

    #[test]
    fn full_scrollback_infers_the_shift_despite_an_in_place_prompt() {
        let mut cache = PaneRowCache::default();
        capture(&mut cache, &screen(0, 16, &["> prompt", "status"]), 0, 500);
        // Scrollback is full: max stays put while two lines are appended and the
        // agent redraws its prompt box in place.
        let outcome = capture(
            &mut cache,
            &screen(2, 16, &["> typing", "status 2"]),
            0,
            500,
        );
        assert_eq!(outcome, CaptureOutcome::Appended(2));
        let history = history(&cache);
        assert_eq!(history.first().map(String::as_str), Some("line 0"));
        assert_eq!(history[15], "line 15");
        assert_eq!(history.last().map(String::as_str), Some("status 2"));
    }

    #[test]
    fn pruning_that_shrinks_scrollback_still_infers_the_shift() {
        let mut cache = PaneRowCache::default();
        capture(&mut cache, &screen(0, 12, &[]), 0, 900);
        let outcome = capture(&mut cache, &screen(4, 12, &[]), 0, 700);
        assert_eq!(outcome, CaptureOutcome::Appended(4));
        assert_eq!(cache.contiguous_depth(), 16);
    }

    #[test]
    fn unchanged_screen_appends_nothing() {
        let mut cache = PaneRowCache::default();
        capture(&mut cache, &screen(0, 8, &[]), 0, 10);
        assert_eq!(
            capture(&mut cache, &screen(0, 8, &[]), 0, 10),
            CaptureOutcome::Appended(0)
        );
        assert_eq!(cache.contiguous_depth(), 8);
    }

    #[test]
    fn unexplained_redraw_reseeds_instead_of_guessing() {
        let mut cache = PaneRowCache::default();
        capture(&mut cache, &screen(0, 8, &[]), 0, 50);
        let unrelated: Vec<Vec<CellData>> = (0..8).map(|n| line(&format!("other {n}"))).collect();
        assert_eq!(
            capture(&mut cache, &unrelated, 0, 50),
            CaptureOutcome::Seeded
        );
        assert_eq!(cache.contiguous_depth(), 8);
        assert_eq!(history(&cache)[0], "other 0");
    }

    #[test]
    fn more_than_a_screen_of_output_leaves_a_gap() {
        let mut cache = PaneRowCache::default();
        capture(&mut cache, &screen(0, 8, &[]), 0, 0);
        assert_eq!(
            capture(&mut cache, &screen(20, 8, &[]), 0, 20),
            CaptureOutcome::Appended(20)
        );
        assert_eq!(cache.contiguous_depth(), 8, "lines 8..20 were never seen");
        assert_eq!(cache.row(27).map(text).as_deref(), Some("line 0"));
    }

    #[test]
    fn server_scrolled_viewports_fill_history_above() {
        let mut cache = PaneRowCache::default();
        // Live screen shows lines 20..28; 20 lines of scrollback exist.
        capture(&mut cache, &screen(20, 8, &[]), 0, 20);
        // The server scrolls up 8 rows, showing lines 12..20.
        capture(&mut cache, &screen(12, 8, &[]), 8, 20);
        let expected: Vec<String> = (12..28).map(|n| format!("line {n}")).collect();
        assert_eq!(history(&cache), expected);
        // Output arrives while scrolled: the pinned view's offset grows.
        assert_eq!(
            capture(&mut cache, &screen(12, 8, &[]), 10, 22),
            CaptureOutcome::Appended(2)
        );
        assert_eq!(cache.row(10 + 7).map(text).as_deref(), Some("line 12"));
    }

    #[test]
    fn drifted_scrolled_viewport_reseeds() {
        let mut cache = PaneRowCache::default();
        capture(&mut cache, &screen(20, 8, &[]), 0, 20);
        capture(&mut cache, &screen(12, 8, &[]), 8, 20);
        // Scrollback is full: lines were appended and pruned, so max didn't move
        // and the arithmetic now places different content over cached lines.
        assert_eq!(
            capture(&mut cache, &screen(14, 8, &[]), 8, 20),
            CaptureOutcome::Seeded
        );
    }

    #[test]
    fn width_or_height_change_reseeds() {
        let mut cache = PaneRowCache::default();
        capture(&mut cache, &screen(0, 8, &[]), 0, 0);
        assert_eq!(
            capture(&mut cache, &screen(1, 9, &[]), 0, 1),
            CaptureOutcome::Seeded
        );
        let narrow: Vec<Vec<CellData>> = screen(2, 9, &[])
            .into_iter()
            .map(|mut row| {
                row.truncate(WIDTH - 1);
                row
            })
            .collect();
        assert_eq!(capture(&mut cache, &narrow, 0, 2), CaptureOutcome::Seeded);
    }

    #[test]
    fn a_gap_at_the_bottom_does_not_hide_cached_history_above_it() {
        let mut cache = PaneRowCache::default();
        // Lines 20..28 live, then the server scrolls up and shows 12..20.
        capture(&mut cache, &screen(20, 8, &[]), 0, 20);
        capture(&mut cache, &screen(12, 8, &[]), 8, 20);
        // Output arrives while the server's view is pinned: 4 new lines the
        // client never sees, leaving a gap at the bottom.
        capture(&mut cache, &screen(12, 8, &[]), 12, 24);
        assert_eq!(cache.contiguous_depth(), 0);
        assert!(cache.has_rows(12, 8), "lines 12..20 still serve a view");
        assert!(!cache.has_rows(0, 8), "the unseen bottom lines don't");
    }

    #[test]
    fn eviction_keeps_the_newest_rows() {
        let mut cache = PaneRowCache::with_max_rows(10);
        capture(&mut cache, &screen(0, 8, &[]), 0, 0);
        capture(&mut cache, &screen(6, 8, &[]), 0, 6);
        assert_eq!(cache.rows.len(), 10);
        assert_eq!(history(&cache).first().map(String::as_str), Some("line 4"));
    }
}
