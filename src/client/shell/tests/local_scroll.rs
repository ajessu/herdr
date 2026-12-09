//! Fork: client-side pane scrolling from the row cache.

use super::*;

const HEIGHT: u16 = 4;
const WIDTH: u16 = 6;

/// A full surface whose one pane shows output lines `first..first + HEIGHT`.
fn output_surface(revision: u64, first: usize, max_offset: u64) -> PaneSurfaceFrame {
    let lines: Vec<String> = (first..first + usize::from(HEIGHT))
        .map(|n| format!("{:<width$}", format!("l{n}"), width = usize::from(WIDTH)))
        .collect();
    let mut pane_surface = surface();
    pane_surface.surface_revision = revision;
    pane_surface.frame = FrameData::from_ratatui_buffer_with_hyperlinks(
        &Buffer::with_lines(lines.iter().map(String::as_str)),
        None,
        &[],
    );
    let rect = SurfaceRect {
        x: 0,
        y: 0,
        width: WIDTH,
        height: HEIGHT,
    };
    let pane = &mut pane_surface.panes[0];
    pane.content_revision = revision;
    pane.rect = rect;
    pane.inner_rect = rect;
    pane.scroll = Some(crate::protocol::PaneSurfaceScrollMetrics {
        offset_from_bottom: 0,
        max_offset_from_bottom: max_offset,
        viewport_rows: u64::from(HEIGHT),
    });
    pane_surface
}

/// A shell whose pane has streamed output lines 0..8 past the client.
fn streamed_state() -> ClientShellState {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(output_surface(1, 0, 0));
    state.set_pane_surface(output_surface(2, 4, 4));
    state.compose(106, 20).expect("composed frame");
    state
}

fn wheel(state: &mut ClientShellState, kind: MouseEventKind) -> ClientShellInput {
    let pane = state.hits.panes[0].clone();
    state.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
        kind,
        column: pane.inner_rect.x + 1,
        row: pane.inner_rect.y + 1,
        modifiers: KeyModifiers::empty(),
    })])
}

fn pane_text(state: &mut ClientShellState) -> Vec<String> {
    let composed = state.compose(106, 20).expect("composed frame");
    let inner = state.hits.panes[0].inner_rect;
    frame_rows(&composed.frame)
        .into_iter()
        .skip(usize::from(inner.y))
        .take(usize::from(inner.height))
        .map(|row| {
            row.chars()
                .skip(usize::from(inner.x))
                .take(usize::from(inner.width))
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

#[test]
fn wheel_scrolls_cached_history_without_asking_the_server() {
    let mut state = streamed_state();
    let up = wheel(&mut state, MouseEventKind::ScrollUp);
    assert!(up.requests.is_empty(), "no pane input reaches the server");
    assert!(
        up.actions.is_empty(),
        "no scroll request reaches the server"
    );
    assert!(up.repaint);
    assert_eq!(pane_text(&mut state), ["l1", "l2", "l3", "l4"]);
    assert_eq!(
        state.hits.panes[0]
            .scroll
            .map(|scroll| scroll.offset_from_bottom),
        Some(3)
    );
}

#[test]
fn wheeling_back_to_the_bottom_returns_to_the_live_view() {
    let mut state = streamed_state();
    wheel(&mut state, MouseEventKind::ScrollUp);
    let down = wheel(&mut state, MouseEventKind::ScrollDown);
    assert!(down.requests.is_empty());
    assert!(!state.local_scroll.any_view());
    assert_eq!(pane_text(&mut state), ["l4", "l5", "l6", "l7"]);
}

#[test]
fn live_output_keeps_a_locally_scrolled_view_in_place() {
    let mut state = streamed_state();
    wheel(&mut state, MouseEventKind::ScrollUp);
    state.set_pane_surface(output_surface(3, 6, 6));
    assert_eq!(pane_text(&mut state), ["l1", "l2", "l3", "l4"]);
    assert_eq!(state.local_scroll.view_offset("pane_1"), Some(5));
}

#[test]
fn typing_returns_a_locally_scrolled_pane_to_live() {
    let mut state = streamed_state();
    wheel(&mut state, MouseEventKind::ScrollUp);
    let typed = state.handle_raw_events(vec![RawInputEvent::Key(crate::input::TerminalKey::new(
        KeyCode::Char('x'),
        KeyModifiers::NONE,
    ))]);
    assert!(!typed.requests.is_empty(), "the key still reaches the pane");
    assert!(!state.local_scroll.any_view());
    assert_eq!(pane_text(&mut state), ["l4", "l5", "l6", "l7"]);
}

#[test]
fn wheel_past_the_cache_falls_back_to_the_server() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    // Only one screen has been seen, but the server holds 20 lines of history.
    state.set_pane_surface(output_surface(1, 20, 20));
    state.compose(106, 20).expect("composed frame");
    let up = wheel(&mut state, MouseEventKind::ScrollUp);
    assert!(
        matches!(
            &up.actions[..],
            [ClientShellAction::Endpoint { request, .. }]
                if matches!(
                    &request.method,
                    crate::api::schema::Method::PaneScroll(params) if params.offset_from_bottom == 3
                )
        ),
        "the server scrolls to the exact target instead"
    );
    assert!(!state.local_scroll.any_view());
}

#[test]
fn scrolling_past_the_cache_keeps_the_view_until_the_server_takes_over() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    // The server holds 20 lines of history; the client has seen lines 10..18.
    state.set_pane_surface(output_surface(1, 10, 16));
    state.set_pane_surface(output_surface(2, 14, 20));
    state.compose(106, 20).expect("composed frame");
    wheel(&mut state, MouseEventKind::ScrollUp);
    assert_eq!(pane_text(&mut state), ["l11", "l12", "l13", "l14"]);
    // Offset 6 needs uncached rows: the view moves locally to the cache's edge.
    let edge = wheel(&mut state, MouseEventKind::ScrollUp);
    assert_eq!(requested_scroll(&edge), None);
    assert_eq!(pane_text(&mut state), ["l10", "l11", "l12", "l13"]);
    // At the edge, the server scrolls to the exact target.
    let up = wheel(&mut state, MouseEventKind::ScrollUp);
    assert_eq!(requested_scroll(&up), Some(7));
    assert_eq!(
        pane_text(&mut state),
        ["l10", "l11", "l12", "l13"],
        "no jump while the server catches up"
    );
    let mut scrolled = output_surface(3, 7, 20);
    if let Some(scroll) = scrolled.panes[0].scroll.as_mut() {
        scroll.offset_from_bottom = 7;
    }
    state.set_pane_surface(scrolled);
    assert!(
        !state.local_scroll.any_view(),
        "the server's view took over"
    );
    assert_eq!(pane_text(&mut state), ["l7", "l8", "l9", "l10"]);
}

#[test]
fn clicking_a_locally_scrolled_pane_moves_the_server_there_first() {
    let mut state = streamed_state();
    wheel(&mut state, MouseEventKind::ScrollUp);
    let click = wheel(&mut state, MouseEventKind::Down(MouseButton::Left));
    assert_eq!(requested_scroll(&click), Some(3));
}

fn requested_scroll(input: &ClientShellInput) -> Option<u64> {
    input.actions.iter().find_map(|action| match action {
        ClientShellAction::Endpoint { request, .. } => match &request.method {
            crate::api::schema::Method::PaneScroll(params) => Some(params.offset_from_bottom),
            _ => None,
        },
        _ => None,
    })
}

#[test]
fn panes_that_take_the_mouse_still_get_the_wheel() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(output_surface(1, 0, 0));
    let mut reporting = output_surface(2, 4, 4);
    reporting.panes[0].mouse_reporting = true;
    state.set_pane_surface(reporting);
    state.compose(106, 20).expect("composed frame");
    let up = wheel(&mut state, MouseEventKind::ScrollUp);
    assert!(!up.requests.is_empty());
    assert!(!state.local_scroll.any_view());
}

#[test]
fn disabled_local_scroll_keeps_the_server_path() {
    let mut config = Config::default();
    config.ui.local_scroll = false;
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(output_surface(1, 0, 0));
    state.set_pane_surface(output_surface(2, 4, 4));
    state.compose(106, 20).expect("composed frame");
    let up = wheel(&mut state, MouseEventKind::ScrollUp);
    assert!(!up.requests.is_empty());
}

#[test]
fn up_down_up_stays_local_after_output_arrives_while_the_server_was_scrolled() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(output_surface(1, 10, 16));
    state.set_pane_surface(output_surface(2, 14, 20));
    state.compose(106, 20).expect("composed frame");
    wheel(&mut state, MouseEventKind::ScrollUp); // local, offset 3
    wheel(&mut state, MouseEventKind::ScrollUp); // local, offset 4 (cache edge)
    let past = wheel(&mut state, MouseEventKind::ScrollUp);
    assert_eq!(
        requested_scroll(&past),
        Some(7),
        "past the cache, the server scrolls"
    );
    let request_id = match &past.actions[..] {
        [ClientShellAction::Endpoint { request, .. }] => request.id.clone(),
        other => panic!("expected one scroll request, got {}", other.len()),
    };
    state.handle_endpoint_result("boot-1", &request_id, Ok(pane_scroll_result(7, 20, 4)));
    let scrolled_surface = |revision, offset, max| {
        let mut surface = output_surface(revision, 7, max);
        if let Some(scroll) = surface.panes[0].scroll.as_mut() {
            scroll.offset_from_bottom = offset;
        }
        surface
    };
    state.set_pane_surface(scrolled_surface(3, 7, 20));
    // The agent prints two lines while the server's view is pinned.
    state.set_pane_surface(scrolled_surface(4, 9, 22));
    state.compose(106, 20).expect("composed frame");

    let down = wheel(&mut state, MouseEventKind::ScrollDown);
    assert_eq!(
        requested_scroll(&down),
        Some(0),
        "the server returns to live"
    );
    assert_eq!(state.local_scroll.view_offset("pane_1"), Some(6));
    assert_eq!(pane_text(&mut state), ["l10", "l11", "l12", "l13"]);

    let up = wheel(&mut state, MouseEventKind::ScrollUp);
    assert_eq!(requested_scroll(&up), None, "back up is served locally");
    assert_eq!(state.local_scroll.view_offset("pane_1"), Some(9));
    assert_eq!(pane_text(&mut state), ["l7", "l8", "l9", "l10"]);
}
