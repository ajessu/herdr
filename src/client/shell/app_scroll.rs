//! Fork: predicted wheel scrolling for apps that take the mouse.
//!
//! Full-screen apps such as Claude Code capture the mouse and scroll their own
//! content, so every wheel tick costs a round trip to the app. This model learns
//! how the app scrolls from the frames it sends: which band of rows moves, how
//! far one wheel tick moves it, and what content sits at each position of the
//! app's scrollable area. On a wheel tick the client can then draw the band
//! where the app is about to put it, from rows it has already seen, while the
//! tick still travels to the app. The app's next frame replaces the prediction.
//!
//! Design, history, measurements and open items: `fork/local-scroll/README.md`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::scroll_cache::CachedRow;

/// Rows of the app's scrollable content kept per pane.
const MAX_LINES: usize = 5_000;
/// Fewest moved rows that count as a scroll rather than an edit.
const MIN_MOVED_ROWS: usize = 3;
/// Ticks the app hasn't answered within this window are dropped: the app was
/// probably already at the end of its content.
const PENDING_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Moves in a row whose rows agreed with the cache before predictions resume.
const TRUSTED_MOVES: u8 = 2;
/// Blank rows allowed inside one run of moved rows.
const MAX_GAP: usize = 3;

#[derive(Debug, Default)]
pub(crate) struct AppScrollModel {
    width: usize,
    previous: Option<Vec<CachedRow>>,
    /// Rows `[start, end)` of the pane that scroll.
    band: Option<(usize, usize)>,
    /// Content position of the band's first row in the last confirmed frame.
    top: i64,
    lines: BTreeMap<i64, CachedRow>,
    /// Lines one wheel tick moves the content.
    step: Option<i64>,
    /// Wheel ticks sent but not yet reflected in a frame: negative is up.
    pending: i64,
    pending_since: Option<Instant>,
    /// Consecutive moves whose rows agreed with the cached positions.
    verified_moves: u8,
}

/// A vertical move of content between two frames: `shift` rows down (positive,
/// scrolling up) or up (negative), over the rows in `moved`.
struct Shift {
    shift: i64,
    moved: Vec<usize>,
}

fn detect_shift(previous: &[CachedRow], next: &[CachedRow]) -> Option<Shift> {
    let height = next.len() as i64;
    let unchanged = (0..next.len())
        .filter(|i| !next[*i].is_blank() && next[*i].fingerprint() == previous[*i].fingerprint())
        .count();
    let mut best: Option<Shift> = None;
    for shift in (1 - height)..height {
        if shift == 0 {
            continue;
        }
        let moved: Vec<usize> = (0..next.len())
            .filter(|i| {
                let from = *i as i64 - shift;
                // A row that also matches itself didn't move: repeated static
                // rows (a prompt box's rules) are not evidence of a scroll.
                (0..height).contains(&from)
                    && !next[*i].is_blank()
                    && next[*i].fingerprint() == previous[from as usize].fingerprint()
                    && next[*i].fingerprint() != previous[*i].fingerprint()
            })
            .collect();
        let moved = largest_run(&moved);
        if best
            .as_ref()
            .is_none_or(|best| moved.len() > best.moved.len())
        {
            best = Some(Shift { shift, moved });
        }
    }
    best.filter(|best| best.moved.len() >= MIN_MOVED_ROWS && best.moved.len() > unchanged)
}

/// The longest run of rows in `rows` (sorted) whose gaps are at most `MAX_GAP`.
fn largest_run(rows: &[usize]) -> Vec<usize> {
    let mut best: &[usize] = &[];
    let mut start = 0;
    for index in 1..=rows.len() {
        let breaks = index == rows.len() || rows[index] - rows[index - 1] > MAX_GAP + 1;
        if breaks {
            if index - start > best.len() {
                best = &rows[start..index];
            }
            start = index;
        }
    }
    best.to_vec()
}

impl AppScrollModel {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Records one confirmed frame of the pane, top to bottom.
    pub(crate) fn observe(&mut self, rows: Vec<CachedRow>, now: Instant) {
        let width = rows.first().map_or(0, CachedRow::width);
        let Some(previous) = self.previous.take() else {
            self.width = width;
            self.previous = Some(rows);
            return;
        };
        if previous.len() != rows.len() || width != self.width {
            self.reset();
            self.width = width;
            self.previous = Some(rows);
            return;
        }
        if let Some(Shift { shift, moved }) = detect_shift(&previous, &rows) {
            let height = rows.len() as i64;
            let first = *moved.first().unwrap_or(&0) as i64;
            let last = *moved.last().unwrap_or(&0) as i64;
            // Rows revealed by the move belong to the band too.
            let start = (first - shift.max(0)).clamp(0, height - 1);
            let end = (last + 1 - shift.min(0)).clamp(start + 1, height);
            let anchor = first;
            let anchor_line = match self.band {
                Some((old_start, _)) => self.top + (anchor - shift - old_start as i64),
                None => anchor - shift,
            };
            if self.band.is_none() {
                // The frame before the first move is the first one whose
                // positions are known: keep its rows too.
                for row in start..end {
                    let line = anchor_line + (row - (anchor - shift));
                    self.lines.insert(line, previous[row as usize].clone());
                }
            }
            self.band = Some((start as usize, end as usize));
            self.top = anchor_line - (anchor - start);
            self.verify(&rows[start as usize..end as usize]);
            self.learn(shift, now);
            tracing::debug!(
                shift,
                moved = moved.len(),
                band_start = start,
                band_end = end,
                pending = self.pending,
                step = ?self.step,
                lines = self.lines.len(),
                "app scroll frame moved"
            );
        } else if let Some((start, end)) = self.band {
            let band_changed =
                (start..end).any(|row| rows[row].fingerprint() != previous[row].fingerprint());
            if band_changed {
                match self.locate(&rows[start..end]) {
                    // A jump farther than the band is tall: the content is
                    // already cached elsewhere, so positions still hold.
                    Some(top) => {
                        let shift = self.top - top;
                        self.top = top;
                        self.verify(&rows[start..end]);
                        self.learn(shift, now);
                        tracing::debug!(
                            shift,
                            pending = self.pending,
                            "app scroll frame relocated"
                        );
                    }
                    None => {
                        // Edited in place: cached positions are stale.
                        tracing::debug!(lines = self.lines.len(), "app scroll cache reset");
                        self.lines.clear();
                        self.top = 0;
                        self.verified_moves = 0;
                        self.clear_pending();
                    }
                }
            }
        }
        if let Some((start, end)) = self.band {
            for (offset, row) in rows[start..end].iter().enumerate() {
                self.lines.insert(self.top + offset as i64, row.clone());
            }
            while self.lines.len() > MAX_LINES {
                // Drop the end farthest from what is on screen.
                let (first, last) =
                    match (self.lines.first_key_value(), self.lines.last_key_value()) {
                        (Some((first, _)), Some((last, _))) => (*first, *last),
                        _ => break,
                    };
                if self.top - first > last - self.top {
                    self.lines.pop_first();
                } else {
                    self.lines.pop_last();
                }
            }
        }
        self.previous = Some(rows);
    }

    /// Checks a moved band against what the cache holds at its new position.
    /// Any disagreement means positions drifted: the cache starts over and
    /// predictions wait for fresh agreeing moves.
    fn verify(&mut self, band: &[CachedRow]) {
        let (mut compared, mut differing) = (0usize, 0usize);
        for (offset, row) in band.iter().enumerate() {
            if row.is_blank() {
                continue;
            }
            if let Some(cached) = self.lines.get(&(self.top + offset as i64)) {
                compared += 1;
                differing += usize::from(cached.fingerprint() != row.fingerprint());
            }
        }
        if differing > 0 {
            tracing::debug!(compared, differing, "app scroll positions drifted");
            self.lines.clear();
            self.verified_moves = 0;
        } else if compared > 0 {
            self.verified_moves = self.verified_moves.saturating_add(1);
        }
    }

    /// The one content position whose cached rows match `band`, if any.
    fn locate(&self, band: &[CachedRow]) -> Option<i64> {
        let first = band.iter().position(|row| !row.is_blank())?;
        let mut found = self
            .lines
            .iter()
            .filter(|(_, row)| row.fingerprint() == band[first].fingerprint())
            .map(|(line, _)| line - first as i64)
            .filter(|top| {
                let (mut compared, mut matched) = (0usize, 0usize);
                for (offset, row) in band.iter().enumerate() {
                    if row.is_blank() {
                        continue;
                    }
                    compared += 1;
                    matched += usize::from(
                        self.lines
                            .get(&(top + offset as i64))
                            .is_some_and(|cached| cached.fingerprint() == row.fingerprint()),
                    );
                }
                compared >= MIN_MOVED_ROWS && matched == compared
            });
        let top = found.next()?;
        found.next().is_none().then_some(top)
    }

    /// Learns the step from a move the app made for pending ticks, and marks
    /// those ticks as answered.
    fn learn(&mut self, shift: i64, now: Instant) {
        // Scrolling up (negative pending) moves content down (positive shift).
        if shift == 0 || self.pending == 0 || self.pending.signum() == shift.signum() {
            return;
        }
        let ticks = self.pending.abs();
        let moved = shift.abs();
        // Every step stored or used here is at least one line. A frame that
        // answers a single tick measures the step exactly; otherwise bursts of
        // ticks give a rounded estimate until such a frame arrives.
        if ticks == 1 {
            self.step = Some(moved.max(1));
        } else if self.step.is_none() {
            self.step = Some(((moved + ticks / 2) / ticks).max(1));
        }
        let step = self.step.unwrap_or(1).max(1);
        let answered = ((moved + step / 2) / step).clamp(1, ticks);
        self.pending += answered * shift.signum();
        self.pending_since = (self.pending != 0).then_some(now);
    }

    /// Records a wheel tick sent to the app.
    pub(crate) fn wheel(&mut self, up: bool, now: Instant) {
        self.expire(now);
        self.pending += if up { -1 } else { 1 };
        if self.pending_since.is_none() {
            self.pending_since = Some(now);
        }
    }

    /// Forgets ticks after input that may move the app's content elsewhere.
    pub(crate) fn clear_pending(&mut self) {
        self.pending = 0;
        self.pending_since = None;
    }

    fn expire(&mut self, now: Instant) {
        if self
            .pending_since
            .is_some_and(|since| now.duration_since(since) > PENDING_TIMEOUT)
        {
            self.clear_pending();
        }
    }

    /// Where the band will be once the app answers the pending ticks: its first
    /// pane row and the rows to draw, when every one of them is known.
    pub(crate) fn prediction(&self, now: Instant) -> Option<(usize, Vec<&CachedRow>)> {
        if self.pending == 0
            || self.verified_moves < TRUSTED_MOVES
            || self
                .pending_since
                .is_some_and(|since| now.duration_since(since) > PENDING_TIMEOUT)
        {
            return None;
        }
        let step = self.step?;
        let (start, end) = self.band?;
        let top = self.top + self.pending * step;
        let rows = (0..(end - start) as i64)
            .map(|offset| self.lines.get(&(top + offset)))
            .collect::<Option<Vec<_>>>()?;
        Some((start, rows))
    }

    pub(crate) fn is_predicting(&self, now: Instant) -> bool {
        self.prediction(now).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::CellData;

    const HEIGHT: usize = 10;
    const PROMPT: usize = 3;

    fn row(text: &str) -> CachedRow {
        let mut cells: Vec<CellData> = text
            .chars()
            .map(|c| CellData {
                symbol: c.to_string(),
                fg: 0,
                bg: 0,
                modifier: 0,
                skip: false,
                hyperlink: None,
            })
            .collect();
        cells.resize_with(16, || CellData {
            symbol: " ".into(),
            fg: 0,
            bg: 0,
            modifier: 0,
            skip: false,
            hyperlink: None,
        });
        CachedRow::from_cells(&cells, &[])
    }

    /// A full-screen app showing transcript lines from `first` in a 7-row band
    /// above a fixed 3-row prompt box.
    fn frame(first: i64) -> Vec<CachedRow> {
        (0..(HEIGHT - PROMPT) as i64)
            .map(|n| row(&format!("msg {}", first + n)))
            .chain(["> prompt", "  model", "  status"].map(row))
            .collect()
    }

    fn texts(rows: &[&CachedRow]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                (0..row.width())
                    .filter_map(|x| row.cell(x))
                    .map(|cell| cell.symbol.as_str())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    /// The app scrolled up three lines per tick, twice, and back down once.
    fn scrolled_model(now: Instant) -> AppScrollModel {
        let mut model = AppScrollModel::default();
        model.observe(frame(50), now);
        model.wheel(true, now);
        model.observe(frame(47), now);
        model.wheel(true, now);
        model.observe(frame(44), now);
        model.wheel(false, now);
        model.observe(frame(47), now);
        model
    }

    #[test]
    fn learns_the_band_and_the_step_from_the_apps_frames() {
        let now = Instant::now();
        let model = scrolled_model(now);
        assert_eq!(model.band, Some((0, HEIGHT - PROMPT)));
        assert_eq!(model.step, Some(3));
        assert_eq!(model.pending, 0);
    }

    #[test]
    fn predicts_seen_content_before_the_app_answers() {
        let now = Instant::now();
        let mut model = scrolled_model(now);
        model.wheel(true, now);
        let (start, rows) = model.prediction(now).expect("seen rows are predicted");
        assert_eq!(start, 0);
        assert_eq!(texts(&rows).first().map(String::as_str), Some("msg 44"));
        assert_eq!(texts(&rows).last().map(String::as_str), Some("msg 50"));
        // The app answers: the real frame confirms and prediction stops.
        model.observe(frame(44), now);
        assert_eq!(model.prediction(now), None);
    }

    #[test]
    fn does_not_predict_content_it_has_never_seen() {
        let now = Instant::now();
        let mut model = scrolled_model(now);
        model.wheel(true, now);
        model.wheel(true, now); // would need msg 41..43
        assert_eq!(model.prediction(now), None);
    }

    #[test]
    fn the_first_frame_is_remembered_once_positions_are_known() {
        let now = Instant::now();
        let mut model = scrolled_model(now); // showing 47..53, first saw 50..56
        model.wheel(false, now);
        let (_, rows) = model.prediction(now).expect("50..56 were seen first");
        assert_eq!(texts(&rows).first().map(String::as_str), Some("msg 50"));
        assert_eq!(texts(&rows).last().map(String::as_str), Some("msg 56"));
    }

    #[test]
    fn several_pending_ticks_predict_further() {
        let now = Instant::now();
        let mut model = scrolled_model(now); // showing 47..53, seen 44..56
        model.wheel(true, now);
        let (_, one) = model.prediction(now).expect("one tick");
        assert_eq!(texts(&one).first().map(String::as_str), Some("msg 44"));
        model.wheel(false, now);
        model.wheel(false, now);
        let (_, down) = model.prediction(now).expect("net one tick down");
        assert_eq!(texts(&down).first().map(String::as_str), Some("msg 50"));
    }

    #[test]
    fn unanswered_ticks_expire() {
        let now = Instant::now();
        let mut model = scrolled_model(now);
        model.wheel(true, now);
        let later = now + PENDING_TIMEOUT + Duration::from_millis(1);
        assert_eq!(model.prediction(later), None);
        model.wheel(true, later);
        assert_eq!(model.pending, -1, "expired ticks are dropped");
    }

    #[test]
    fn output_scrolling_the_transcript_keeps_positions_consistent() {
        let now = Instant::now();
        let mut model = scrolled_model(now); // showing 47..54
                                             // New output at the bottom pushes the transcript up two lines.
        model.observe(frame(49), now);
        model.wheel(true, now);
        let (_, rows) = model.prediction(now).expect("46..53 were seen");
        assert_eq!(texts(&rows).first().map(String::as_str), Some("msg 46"));
    }

    #[test]
    fn jumps_farther_than_the_band_relocate_by_content() {
        let now = Instant::now();
        let mut model = scrolled_model(now); // showing 47..53, seen 44..56
        for first in [44, 41, 38] {
            model.wheel(true, now);
            model.observe(frame(first), now);
        }
        // A fast flick: four ticks down, answered at once with 50..56, which
        // shares no rows with 38..44 at any shift.
        for _ in 0..4 {
            model.wheel(false, now);
        }
        model.observe(frame(50), now);
        assert_eq!(model.pending, 0, "the jump answered the pending ticks");
        model.wheel(true, now);
        let (_, rows) = model.prediction(now).expect("47..53 were seen");
        assert_eq!(texts(&rows).first().map(String::as_str), Some("msg 47"));
    }

    #[test]
    fn a_relocation_that_does_not_move_never_learns_a_zero_step() {
        let now = Instant::now();
        let mut model = AppScrollModel::default();
        model.observe(frame(50), now);
        model.observe(frame(47), now); // learns the band, no pending ticks
        model.wheel(true, now);
        // Two frames that each blank one band row: the content relocates to
        // the same position, a move of zero lines.
        let mut blanked = frame(47);
        blanked[1] = row("");
        model.observe(blanked.clone(), now);
        blanked[2] = row("");
        model.observe(blanked, now);
        assert_ne!(model.step, Some(0));
        // Further ticks and frames must not divide by a zero step.
        model.wheel(true, now);
        model.observe(frame(44), now);
        model.wheel(true, now);
        let _ = model.prediction(now);
    }

    #[test]
    fn bursts_of_ticks_still_teach_a_step() {
        let now = Instant::now();
        let mut model = AppScrollModel::default();
        model.observe(frame(50), now);
        for _ in 0..2 {
            model.wheel(true, now);
        }
        // Two ticks answered by a 3-line move: not a multiple, still learned.
        model.observe(frame(47), now);
        assert_eq!(model.step, Some(2));
        assert_eq!(model.pending, 0);
        // A single answered tick measures the step exactly.
        model.wheel(false, now);
        model.observe(frame(50), now);
        assert_eq!(model.step, Some(3));
        model.wheel(false, now);
        model.observe(frame(52), now);
        assert_eq!(model.step, Some(2));
    }

    /// Like `frame`, but the prompt box is framed by identical rule rows, as
    /// Claude Code draws it.
    fn ruled_frame(first: i64) -> Vec<CachedRow> {
        (0..10)
            .map(|n| row(&format!("msg {}", first + n)))
            .chain(["────────", "> prompt", "────────", "  status"].map(row))
            .collect()
    }

    #[test]
    fn repeated_static_rows_do_not_join_the_band() {
        let now = Instant::now();
        let mut model = AppScrollModel::default();
        model.observe(ruled_frame(50), now);
        model.wheel(true, now);
        model.wheel(true, now);
        // A 2-line move lines the lower rule up with the upper one.
        model.observe(ruled_frame(48), now);
        assert_eq!(model.band, Some((0, 10)));
    }

    #[test]
    fn drifted_positions_stop_predictions_until_moves_agree_again() {
        let now = Instant::now();
        let mut model = scrolled_model(now); // showing 47..53, trusted
                                             // The app's content changed under the cache: the same move now shows
                                             // rows that disagree with what was cached there.
        let mut changed = frame(44);
        changed[0] = row("msg 44 edited");
        model.wheel(true, now);
        model.observe(changed, now);
        model.wheel(false, now);
        assert_eq!(model.prediction(now), None, "drifted: no prediction");
    }

    #[test]
    fn edits_in_place_forget_positions() {
        let now = Instant::now();
        let mut model = scrolled_model(now);
        let mut edited = frame(47);
        edited[2] = row("rewritten");
        edited[4] = row("also new");
        model.observe(edited, now);
        model.wheel(true, now);
        assert_eq!(model.prediction(now), None);
    }

    #[test]
    fn the_prompt_box_is_not_part_of_the_band() {
        let now = Instant::now();
        let mut model = scrolled_model(now);
        model.wheel(true, now);
        let (start, rows) = model.prediction(now).expect("prediction");
        assert_eq!(start + rows.len(), HEIGHT - PROMPT);
    }
}
