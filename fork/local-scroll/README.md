# Local scroll cache: handoff

Fork feature on branch `feat/local-scroll-cache`. It makes mouse-wheel scrolling
of a pane instant when the client runs on a different machine from the server
(`herdr --remote <host> --session <name>`) over a slow link. This document is the
complete record of why it exists, how it works, how it got here, what was
measured, and what is left. Assume the next person to work on it has nothing
else to go on.

Files in this folder:

- `README.md`: this document.
- `prefetch.patch`: unfinished prefetch work (see "Prefetch" below).
- `bench/`: the pty harnesses used for the measurements below.

## Why

- The user often works from a train: the link to `servertron` (ssh alias `st`,
  reached over a Tailscale relay) had 55–355 ms RTT with heavy jitter, later
  100–300 ms.
- Their usual setup is Eternal Terminal to servertron and `herdr` running
  there. ET queues input through dropouts, but every scroll still waits on the
  link.
- With the Mac client (`herdr --remote st`), sidebar, menus, hover and settings
  are local, but scrollback lives only on the server, so every wheel tick was a
  round trip.
  - Wheel events go to the server as `ClientPaneInputEvent::Mouse`
    (`src/server/clients.rs`) or as `PaneScroll` requests from scrollbar drags
    (`src/client/shell/mouse.rs`).
  - Only one scroll request is in flight at a time; extra ticks are coalesced
    into one target.
  - The Mac client reconnects with backoff up to 2 minutes. While disconnected
    it shows a dimmed last frame and blocks input, which is worse than ET.
- The user's priorities, in their words:
  - "Scrolling is paramount."
  - "I care a lot more about being able to scroll locally than syncing scrolling
    positions with the server."
  - "All lines that we have seen up or down should load locally first if
    available."
  - "cache first, prefetch also. local first is good."
  - "I always scroll with mouse."
- **Scope:** this is client-only work. It helps only when the client runs on
  the machine in front of the user. A client on servertron under ET gains
  nothing from it. The server does not need this branch: it works against an
  unmodified 0.9.5 server.

## Options considered

| Option | Verdict |
|---|---|
| A. Mirror the desktop app (`herdrdev/herdr-app`): stream raw PTY bytes per pane into a client-side libghostty-vt with its own scrollback | Rejected. The app talks only to `herdr-core`, a separate runtime, not to the herdr TUI server. In the TUI it would take days, replace pane rendering (selection, copy mode, graphics, reconnect) and need a wire change. The app replays the screen plus 2,000 history lines on attach and keeps 10,000 lines per pane. |
| **B. Client row cache built from the surfaces the client already receives** | **Chosen.** No protocol change. |
| C. Keep using ET | The fallback. It doesn't fix scrolling. |
| New endpoint method serving history rows by range, plus a counter of trimmed lines (the original "Phase 2") | Deferred. It needs an advertised method and a codec change. Prefetch was redesigned around the existing `PaneRead`. |
| Run Claude Code in classic mode (`CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1` or `/tui default`), so its transcript goes into normal scrollback | Rejected by the user: it means relaunching every Claude session. `CLAUDE_CODE_DISABLE_MOUSE=1` keeps fullscreen but the wheel then scrolls nothing. `CLAUDE_CODE_DISABLE_MOUSE_CLICKS=1` still captures the wheel. Fullscreen is the default for accounts first used on or after 2026-05-06. |

## Protocol facts this relies on

- The server owns panes, terminal state (libghostty-vt) and scrollback. The
  client only draws.
- Pane content arrives as `PaneSurfaceFrame` / `PaneSurfacePatch`. Each pane
  carries `PaneSurfacePane` metadata (`src/protocol/wire.rs`):
  - `scroll { offset_from_bottom, max_offset_from_bottom, viewport_rows }`
  - `content_revision`
  - `mouse_reporting`
  - `alternate_screen_active`
  - `inner_rect`, `scrollbar_rect`
- Server scroll position is per pane. It is moved by the `PaneScroll {
  offset_from_bottom }` endpoint method (client side `push_pane_scroll_offset`,
  `PendingEndpointKind::PaneScroll`) or by forwarded mouse events.
- History can be read with `PaneRead` (`ReadSource::Recent`, `ReadFormat::Ansi`,
  in `src/api/schema/common.rs`), the same API behind `herdr agent read`. 0.9.5
  already has it.
- Project rules freeze generation-1 codecs (see CLAUDE.md, "Stable client
  endpoint contract"). **This branch makes no wire change.** Keep it that way:
  any new server capability must be a separately advertised method.
- On servertron, all 48 Claude Code panes reported `max_offset_from_bottom = 0`
  with mouse reporting on. Claude Code fullscreen keeps its transcript in its
  own UI, never in terminal scrollback. That is why part 2 below exists.

## Design

The work comes in two parts, both in `src/client/shell/`.

### Part 1: row cache for normal panes

**`scroll_cache.rs`: `PaneRowCache` and `CachedRow`**

- Rows are keyed by an absolute line number. The live bottom row is
  `bottom_line`, which starts at `ORIGIN = 1 << 40` so the arithmetic never
  underflows. New output only advances `bottom_line`, so a stored row's key
  never changes.
- `capture(rows, hyperlinks, ViewportScroll)` places each received viewport
  relative to the bottom. The number of lines appended since the last capture
  is found this way:
  1. Use the growth of `max_offset_from_bottom`. It is trusted unless the rows
     contradict it (`shift_counts`).
  2. Otherwise infer it by matching row fingerprints (`infer_shift`). This
     still works once scrollback is full and old lines are pruned. The bottom
     `MAX_TAIL_ROWS = 8` rows are ignored, because prompt boxes redraw in place.
  3. If neither explains the change, reseed. **The cache never guesses**: a
     wrong guess would show wrong rows.
- Scrolled captures are checked for misalignment (`misaligned`).
- The cache is capped at `DEFAULT_MAX_ROWS = 5000`, evicting the oldest rows.
- A change of width, height, or server boot clears it.
- `CachedRow` stores:
  - trimmed cells plus a trailing fill cell;
  - row-local hyperlinks;
  - a fingerprint hash;
  - a `blank` flag.

**`local_scroll.rs`: integration into `ClientShellState`**

- `LocalScrollState` holds, per pane:
  - `PaneLocalScroll { cache, captured_revision, view_top_line, handoff, view_opened_bottom }`
  - for mouse-capturing apps, an `AppPane`.
- **Capture** runs on every installed surface (`state.rs`) and on the patch
  fast path (`surface_patch.rs`). Panes on the alternate screen are not
  cached. Mouse-reporting panes go to the app model (part 2).
- **Wheel** (`local_scroll_wheel`, called from `mouse.rs`):
  - The view is pinned by `view_top_line`, so live output doesn't move it.
  - The server stays at its live bottom, so output keeps feeding the cache.
  - The view moves as far as cached rows allow. Only when it is already at the
    cache edge does it send `PaneScroll(exact target)`. While it waits it keeps
    the cached view painted (the "handoff") until the server's scrolled surface
    arrives.
  - A step that can't move is a no-op.
  - A view needs only the rows it shows (`has_rows`), not every row down to
    the bottom.
- **Exit:**
  - Typing returns the pane to live (`exit_local_scroll_on_typing`). It scans
    outgoing requests, because text keys don't go through
    `push_focused_pane_event`.
  - Scrolling back to the bottom also exits.
- **Selection, Ctrl+click links and copy mode** call `handoff_local_scroll`
  first. That queues a `PaneScroll` to the rows shown, so the server resolves
  the action on the same rows.
- **Rendering** (`paint_local_scroll`, after `blit_pane_surface` in
  `composition.rs`):
  - draws cached rows and a local scrollbar;
  - overrides hit metrics so scrollbar drags use local numbers;
  - `surface_patch.rs` blocks the patch fast path
    (`client_surface_patch.fallback.local_scroll`) while any view is local, so
    live patches can't paint over it.
- **Badge** in the pane's top-right corner, drawn only if the pane is at least
  10 columns wider than the badge. The user asked for it, "like the 1 new
  message marker":
  - `↑N local`
  - `↑N local · M new` (M lines arrived below)
  - `↑N server…` (waiting on the server)
  - `predicted` (part 2)
- **Kill switch:** `ui.local_scroll = false` in `config.toml`. The default is
  `true`, which goes against the fork's convention that chrome features default
  off (UPSTREAM.md Policy); this was deliberate while testing.

### Part 2: predicted scrolling for apps that capture the mouse

**`app_scroll.rs`: `AppScrollModel`, for Claude Code fullscreen, `less --mouse`
and similar apps**

The app owns its scroll position, so every tick must still go to the app. The
client can only *predict* the frame the app is about to send:

- `observe(rows)` runs on each new frame and compares it with the previous one:
  - **`detect_shift`** finds rows that moved by the same distance. A row counts
    as moved only if:
    - it is not blank;
    - it matches the previous frame's row at the shifted position;
    - it does *not* match the previous row at its own position. This last
      check is the fix for identical rule lines, see iteration 8.
  - The band is the `largest_run` of moved rows, allowing gaps of up to
    `MAX_GAP = 3` blank rows, plus the rows the shift revealed.
  - A shift is accepted only if at least `MIN_MOVED_ROWS = 3` rows moved and
    more rows moved than stayed.
  - Band rows are stored in `lines: BTreeMap<content position, CachedRow>`, up
    to `MAX_LINES = 5000`.
  - If the band changed without a detectable shift, `locate` re-finds it by
    content (for big jumps). If that also fails, the cache resets.
- **`verify`** compares every move with the rows already cached at the new
  positions. Any mismatch clears the cache ("app scroll positions drifted").
  Predictions only resume after `TRUSTED_MOVES = 2` moves in a row agree.
- **`learn`** works out lines per wheel tick:
  - A frame that answers one tick sets `step` exactly.
  - A frame that answers a burst gives a rounded estimate.
  - `step` is always at least 1.
- **`wheel`** counts pending ticks. Ticks the app hasn't answered within
  `PENDING_TIMEOUT = 1.5 s` expire (the app was probably at its end).
- **`prediction`** draws the band shifted by `pending × step`, only when:
  - ticks are pending;
  - the model is trusted (two agreeing moves);
  - the step and band are known;
  - every needed line is cached.

  Content never seen is never invented. The app's next real frame replaces the
  prediction.
- Wheel routing in `mouse.rs`: the tick goes to `local_scroll_wheel` first,
  then to `app_scroll_wheel`, then is forwarded to the app as before.

### Hooks in upstream files (kept small for rebases)

- `shell.rs`: module declarations.
- `state.rs`: the field, plus the capture in `install_pane_surface`.
- `config.rs`, `config/model.rs`: `ui.local_scroll`.
- `surface_patch.rs`: capture on the fast path, and the fast-path blocker.
- `composition.rs`: paint and hit metrics.
- `mouse.rs`: wheel routing, `PaneScroll` handoff, left-down handoff.
- `input.rs`: exit on typing.
- `copy_mode.rs`: handoff on entry.
- `main.rs`: config template comment.
- `logging.rs`: the temporary debug default (see Open items).

## History

All times are 2026-12-09/10. Each step is one commit on this branch.

1. **`2b3ffa5a` feat: scroll pane history locally from a client row cache.**
   Part 1 as designed. Tests caught three bugs before the commit:
   - typing didn't exit;
   - small panes lost the view because the server's growth count wasn't
     trusted;
   - wheeling past the cache sent the raw wheel event and the view jumped.
     It now sends an exact `PaneScroll`.
2. User: "is the cache actually running… doesn't feel like it". **`11a9e0c5`**:
   - Cause: a view required every row from the live bottom up
     (`contiguous_depth`). Output that arrived while the server was scrolled
     left a gap, so every step went to the server while the pane printed.
   - Fix: a view needs only its own rows (`has_rows`).
   - Added debug logs for wheel decisions and reseeds.
3. User: "still feels like we are battling against remote loading". **`d30afe6e`**:
   - Cause: a partly uncached step went entirely to the server.
   - Fix: move locally to the cache edge first, and only then ask the server.
   - Made debug logging the default, temporarily.
4. Logs, no commit:
   - 760 wheel decisions, all `local scroll skipped … mouse_reporting=true`,
     on two Claude Code panes.
   - The perceived lag was Claude fullscreen, not the cache.
   - The badge was added in the next commit so the behavior is visible.
5. User would not relaunch Claude sessions ("no way around it?"). **`65e02693`**
   feat: predict wheel scrolling for apps that take the mouse (part 2), plus
   the badge.
6. An automated security review found a divide-by-zero: a relocation could
   learn `step = 0`. **`7f722ef8`**: zero moves teach nothing and the step is
   at least 1. A regression test was added.
7. Logs:
   - 129 app wheel ticks, all `predicting=false`.
   - Cause: the step was learned only when a frame's move divided evenly by the
     ticks it answered. With ticks ~17 ms apart against a 100–300 ms round
     trip, frames always answer bursts.
   - **`f0f02705`**: learn the step from single-tick frames exactly, and from
     bursts by rounding.
8. User: "it is looping through the same content over and over".
   - Log: 1109 ticks (498 predicted), 258 moves, 34 resets.
   - Cause: identical `────` rule rows around Claude's prompt box matched each
     other under 2-line shifts. The band grew into the prompt box (band_end up
     to 34), so content was cached at wrong positions.
   - **`65be59e2`**, the fix:
     - rows unchanged in place don't count as moved;
     - the band is the largest run of moved rows;
     - each move is checked against the cache (`verify`);
     - `TRUSTED_MOVES = 2` before predicting again.
   - Regression test: `repeated_static_rows_do_not_join_the_band`.
9. Pushed `feat/local-scroll-cache` to `origin` (the fork). This document was
   added afterwards.

## Measurements

The harnesses are in `bench/`: Python `pty.fork` plus a minimal VT parser,
120×40 terminal, throwaway remote sessions that were deleted afterwards.

**Normal pane, `bench/scrollbench.py`.** The pane printed 150 lines 20 ms apart,
then the harness scrolled 5 steps up and 5 down.

| Setting | Repaint per step | Rows shown |
|---|---|---|
| `local_scroll = true` | 4.9–8.8 ms | Exact: rows 113–150 → 98–136 and back |
| `local_scroll = false` | 27–1346 ms | 4 of 10 steps got no repaint within 2 s |

**`less --mouse` over 3000 lines, `bench/lessbench.py` (part 2):**

- Back up over lines already seen: **1–2 ms** per tick, before and after
  `65be59e2`.
- Down into unseen lines: 95–122 ms, sometimes 325–539 ms or no repaint within
  1.5 s. That is one network round trip, as expected. After `65be59e2` the
  slow outliers were put down to the train link, but a regression on that path
  was not ruled out.

**Usage:**

- `python3 -I bench/scrollbench.py <herdr-binary> bench/config-true.toml st <session>`
- `python3 -I bench/lessbench.py <binary> <session>`
- `bench/updownup.py <binary> <config> <session> <phase>`
- `bench/probe.py`: first-paint probe.

**Lessons from writing the harness:**

- Wait about 20 s for the remote attach.
- Answer the client's `ESC[c` device-attributes query, or it stalls.
- Detect repaints by parsing the screen, not by watching for raw output.

## Prefetch (planned, not wired)

**What it is:** history the client has *never* received, such as output from
before it attached, can't come from the cache. Prefetch would fetch a few
hundred rows above the view in the background, so that history also scrolls
locally ("cache first, prefetch also"). It helps normal panes only. Claude
fullscreen has no terminal scrollback to fetch.

**What exists:** `prefetch.patch`. It is a stash made at commit `d30afe6e` and
touches only `scroll_cache.rs`. Apply it with `git apply --3way`. It adds:

- `CachedRow.text_hash`: a fingerprint of the text alone, because ANSI history
  never byte-matches live surface cells;
- `PaneRowCache::width()`;
- `fill_from_history(rows) -> Option<usize>`:
  - places a read by matching its last `HISTORY_ANCHOR_ROWS = 4` non-blank rows
    to one unique cached position;
  - rejects the read if more than 10% of overlapping rows disagree, or if the
    width differs;
  - never overwrites rows seen live;
- five tests.

It was stashed only because nothing calls it yet, which would trigger dead-code
warnings.

**Wiring still needed:**

1. On attach or first scroll, and when the view nears the cache top, send
   `PaneRead { source: Recent, format: Ansi, lines: N }` for the pane. Route
   its reply through a new `PendingEndpointKind`.
2. Add a `pub(crate)` helper, e.g. `render_ansi_rows(ansi, cols)` in
   `src/pane.rs` (`mod terminal` there is private). It would feed the ANSI into
   a throwaway `crate::ghostty::Terminal` and return `CellData` rows.
3. Call `fill_from_history`. A Recent read can end above the screen bottom,
   which is why placement uses text anchors rather than line counts.

## Testing

- **Run the suite:** `CARGO_TARGET_DIR=<main checkout>/target cargo nextest run --locked --no-fail-fast`.
  - Last full run: 4234 passed, 13 skipped.
  - Run one test with `-E 'test(name)'`.
- **Don't use plain `cargo test`.** It dies with SIGPIPE partway through and
  shows unrelated failures from tests interfering with each other.
- **Flaky:** `remote_attach ssh_check_message_is_visible_while_authentication_waits`
  passes on rerun.
- **Lint:** `cargo fmt --check` and `cargo clippy --bin herdr --tests --locked`.
  Two existing warnings are in files this branch doesn't touch.
- **Tests added:**
  - unit tests in all three modules;
  - shell-level tests in `src/client/shell/tests/local_scroll.rs`: up/down/up
    from cache, the view held past the cache, a click handoff, mouse apps
    getting every tick, seen content predicted, unseen content not predicted.
- **Release build for the Mac:** `cargo build --release --locked --target aarch64-apple-darwin --bin herdr`.
- **Restarting the client:** a running client keeps its old binary. Detach
  (prefix `q`) and run `herdr --remote st --session <name>` again.
- **Logs:** the client log is `~/.config/herdr/herdr-client.log`
  (`~/.config/herdr-dev/` for debug builds). Filter with `HERDR_LOG`.
  - Messages to grep for: `local scroll wheel`, `local scroll cache reseeded`,
    `app scroll frame moved`, `app scroll positions drifted`.

## Open items

1. **Revert the temporary logging default** in `src/logging.rs` (back to
   `herdr=info`) before relying on this long term. Use `HERDR_LOG` to debug
   instead.
2. **Validate `65be59e2` on real Claude Code.** It has only been tested with
   unit tests and `less`.
   - Signs of success in the log: `predicting=true` on wheel lines, and few
     "positions drifted" resets.
   - The first ticks per pane still cost a round trip while the model learns.
   - Fast flicks with app-side acceleration may show a one-frame correction.
3. **Prefetch:** wire it as described above.
4. **`just check`** has not been run end to end; its Windows stage needs the
   SDK, which isn't set up on the Mac.
5. **Profile multiple panes.** Capture adds hashing and copying for each pane
   whose content changed. The project rules ask for 1 vs 15+ panes
   (`just bench-render-scale`).
6. **Known limit:** if more than a screen of output arrives between updates
   while scrollback is full, the cache reseeds and loses the history above. It
   never shows wrong rows.
7. **Ideas not done:**
   - queue input during Mac client reconnects the way ET does;
   - coalesce wheel ticks.
8. **Before syncing upstream:** decide whether `ui.local_scroll` should
   default to off, per fork policy. The feature is listed in README's "this
   fork" section.

## Mac setup made during this work (local machine state, not in git)

- `~/.local/bin/herdr` points to this worktree's release build. The previous
  target is saved in `~/.local/bin/.herdr-previous-target`. To revert:
  `ln -sfn "$(cat ~/.local/bin/.herdr-previous-target)" ~/.local/bin/herdr`.
- `~/.config/herdr/config.toml` is servertron's config, with Mac-only
  `agent_panel_scope = "current"` and `mobile_width_threshold = 0`. The original
  is in `config.toml.mac-before-servertron.bak`. `[[keys.command]]` bindings
  apply under `--remote` only with `--remote-keybindings server`.
- The Mac's own herdr server was stopped. Running plain `herdr` on the Mac
  starts one again.
- `cargo-nextest` is installed from Homebrew.
