//! Fork: zellij-style sidebar (rail, overflow badges, pending styling).

use super::*;
use crate::api::schema::Method;
use crate::client::shell::sidebar_chrome::SidebarJump;
use crate::client::shell::tab_trail::{BACK, FORWARD};

fn workspaces_snapshot(count: usize, focused: usize) -> ClientShellSnapshot {
    let mut snapshot = snapshot();
    let template = snapshot.workspaces[0].clone();
    snapshot.workspaces = (0..count)
        .map(|index| ClientShellWorkspace {
            workspace_id: format!("ws_{}", index + 1),
            number: index + 1,
            label: format!("space-{}", index + 1),
            focused: index == focused,
            ..template.clone()
        })
        .collect();
    snapshot.focused_workspace_id = Some(format!("ws_{}", focused + 1));
    snapshot
}

fn agent(index: usize, status: AgentStatus, focused: bool) -> ClientShellAgent {
    ClientShellAgent {
        pane_id: format!("pane_{}", index + 1),
        workspace_id: "ws_1".into(),
        tab_id: "tab_1".into(),
        name: Some("pi".into()),
        display_agent: None,
        agent: Some("pi".into()),
        title: None,
        terminal_title: None,
        terminal_title_stripped: None,
        agent_status: status,
        state_change_seq: 1,
        state_labels: vec![("working".into(), "thinking".into())],
        tokens: Vec::new(),
        focused,
    }
}

fn agents_snapshot(statuses: &[AgentStatus]) -> ClientShellSnapshot {
    let mut snapshot = snapshot();
    snapshot.agents = statuses
        .iter()
        .enumerate()
        .map(|(index, status)| agent(index, *status, index == 0))
        .collect();
    snapshot
}

fn shell(
    snapshot: ClientShellSnapshot,
    style: crate::config::SidebarStyleConfig,
) -> ClientShellState {
    let mut config = ClientShellConfig::from_config(&Config::default());
    config.sidebar_style = style;
    let mut state = ClientShellState::new(config);
    state.set_snapshot(Box::new(snapshot));
    state.set_pane_surface(surface());
    state
}

fn zellij(snapshot: ClientShellSnapshot) -> ClientShellState {
    shell(snapshot, crate::config::SidebarStyleConfig::Zellij)
}

fn rail(snapshot: ClientShellSnapshot) -> ClientShellState {
    let mut state = zellij(snapshot);
    state.sidebar_collapsed = true;
    state
}

fn mouse(
    state: &mut ClientShellState,
    kind: MouseEventKind,
    column: u16,
    row: u16,
) -> ClientShellInput {
    state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::empty(),
    })])
}

fn click(state: &mut ClientShellState, rect: Rect) -> ClientShellInput {
    mouse(
        state,
        MouseEventKind::Down(MouseButton::Left),
        rect.x,
        rect.y,
    )
}

fn methods(outcome: &ClientShellInput) -> Vec<&Method> {
    outcome
        .actions
        .iter()
        .filter_map(|action| match action {
            ClientShellAction::Endpoint { request, .. } => Some(&request.method),
            _ => None,
        })
        .collect()
}

fn row_text(buffer: &Buffer, y: u16, x: u16, width: u16) -> String {
    (x..x + width)
        .map(|x| buffer[(x, y)].symbol().to_owned())
        .collect()
}

fn compose(state: &mut ClientShellState, cols: u16, rows: u16) -> Buffer {
    state
        .compose(cols, rows)
        .expect("frame")
        .to_ratatui_buffer()
        .expect("buffer")
}

fn badge(state: &ClientShellState, jump: &SidebarJump) -> Rect {
    state
        .hits
        .sidebar_overflow
        .iter()
        .find(|(_, target)| target == jump)
        .map(|(rect, _)| *rect)
        .unwrap_or_else(|| panic!("no badge for {jump:?}"))
}

#[test]
fn upstream_style_keeps_the_four_column_rail() {
    let mut state = shell(
        workspaces_snapshot(3, 0),
        crate::config::SidebarStyleConfig::Upstream,
    );
    state.sidebar_collapsed = true;
    assert_eq!(state.layout(106, 20).sidebar.width, 4);
    state.sidebar_collapsed = false;
    let mut zellij = rail(workspaces_snapshot(3, 0));
    assert_eq!(zellij.layout(106, 20).sidebar.width, 7);
    zellij.sidebar_collapsed = false;
    assert_eq!(
        zellij.layout(106, 20).sidebar.width,
        state.layout(106, 20).sidebar.width,
        "the expanded width is unchanged"
    );
}

#[test]
fn rail_rows_show_marker_number_and_status() {
    let mut projected = workspaces_snapshot(10, 0);
    projected.workspaces[1].agent_status = AgentStatus::Blocked;
    let mut state = rail(projected);
    let buffer = compose(&mut state, 106, 24);
    let palette = &state.config.palette;

    assert_eq!(buffer[(0, 0)].symbol(), " ", "settled: no marker");
    assert_eq!(buffer[(2, 0)].symbol(), "1");
    assert_eq!(buffer[(4, 0)].symbol(), "○");
    assert_eq!(buffer[(2, 0)].bg, palette.active_row_bg, "focused row");

    assert_eq!(buffer[(0, 1)].symbol(), "●", "attention marker");
    assert_eq!(buffer[(0, 1)].fg, palette.accent);
    assert_eq!(buffer[(4, 1)].fg, palette.red);
    assert_eq!(buffer[(2, 1)].fg, palette.overlay0);

    assert_eq!(row_text(&buffer, 9, 2, 2), "10");
    assert_eq!(
        buffer[(5, 9)].symbol(),
        "○",
        "two digits push the icon right"
    );
    assert_eq!(buffer[(6, 9)].symbol(), "│", "separator stays at column 7");
    assert!(state.hits.sidebar_overflow.is_empty(), "everything fits");
}

#[test]
fn rail_badge_counts_hidden_attention_and_jumps_to_it() {
    let mut projected = workspaces_snapshot(12, 0);
    projected.workspaces[8].agent_status = AgentStatus::Blocked;
    let mut state = rail(projected);
    let buffer = compose(&mut state, 106, 16);
    let rect = badge(&state, &SidebarJump::Workspace("ws_9".into()));
    assert_eq!(rect.width, 6, "the reserved row is the click target");
    let text = row_text(&buffer, rect.y, rect.x, rect.width);
    assert!(text.contains('+') && text.contains('◉'), "{text}");
    assert!(
        state.hits.workspaces.iter().all(|hit| hit.rect.y != rect.y),
        "content never shares the badge row"
    );

    let outcome = click(&mut state, rect);
    assert!(matches!(
        methods(&outcome)[..],
        [Method::WorkspaceFocus(target)] if target.workspace_id == "ws_9"
    ));
}

#[test]
fn rail_badge_without_attention_jumps_to_the_nearest_hidden_workspace() {
    let mut state = rail(workspaces_snapshot(12, 0));
    compose(&mut state, 106, 16);
    let last_visible = state.hits.workspaces.len();
    let target = format!("ws_{}", last_visible + 1);
    let rect = badge(&state, &SidebarJump::Workspace(target.clone()));
    let outcome = click(&mut state, rect);
    assert!(matches!(
        methods(&outcome)[..],
        [Method::WorkspaceFocus(focus)] if focus.workspace_id == target
    ));
}

#[test]
fn rail_window_follows_the_focused_workspace() {
    let mut state = rail(workspaces_snapshot(12, 11));
    compose(&mut state, 106, 16);
    assert!(state
        .hits
        .workspaces
        .iter()
        .any(|hit| hit.workspace_id == "ws_12"));
    assert!(
        state
            .hits
            .sidebar_overflow
            .iter()
            .any(|(rect, _)| rect.y == 0),
        "hidden above: badge on the first row"
    );
}

#[test]
fn rail_agent_rows_are_clickable_only_when_they_need_attention() {
    let mut state = rail(agents_snapshot(&[
        AgentStatus::Idle,
        AgentStatus::Idle,
        AgentStatus::Blocked,
    ]));
    let buffer = compose(&mut state, 106, 20);
    let palette = state.config.palette.clone();
    assert_eq!(state.hits.agents.len(), 1);
    let (blocked, pane_id) = state.hits.agents[0].clone();
    assert_eq!(pane_id, "pane_3");
    assert_eq!(buffer[(blocked.x + 2, blocked.y)].bg, palette.surface_dim);
    assert_eq!(buffer[(blocked.x, blocked.y)].symbol(), "●");
    assert_eq!(
        buffer[(blocked.x + 2, blocked.y - 2)].bg,
        palette.active_row_bg,
        "focused agent row"
    );

    let idle = Rect::new(blocked.x + 2, blocked.y - 1, 1, 1);
    assert!(methods(&click(&mut state, idle)).is_empty());
    let outcome = click(&mut state, blocked);
    assert!(matches!(
        methods(&outcome)[..],
        [Method::PaneFocus(target)] if target.pane_id == "pane_3"
    ));
}

#[test]
fn rail_agent_badge_jumps_to_the_hidden_blocked_pane() {
    let mut statuses = vec![AgentStatus::Idle; 20];
    statuses[14] = AgentStatus::Blocked;
    let mut state = rail(agents_snapshot(&statuses));
    compose(&mut state, 106, 16);
    let rect = badge(
        &state,
        &SidebarJump::Pane {
            pane_id: "pane_15".into(),
            index: 14,
        },
    );
    let outcome = click(&mut state, rect);
    assert!(matches!(
        methods(&outcome)[..],
        [Method::PaneFocus(target)] if target.pane_id == "pane_15"
    ));
}

#[test]
fn expanded_spaces_badge_jumps_and_the_target_scrolls_into_view() {
    let mut projected = workspaces_snapshot(30, 0);
    projected.workspaces[24].agent_status = AgentStatus::Blocked;
    let mut state = zellij(projected.clone());
    let buffer = compose(&mut state, 106, 16);
    let rect = badge(&state, &SidebarJump::Workspace("ws_25".into()));
    let body = state.hits.workspace_body;
    assert_eq!(rect.y, body.bottom() - 1);
    assert!(rect.x > body.x + 2, "badge sits right-aligned: {rect:?}");
    assert!(
        rect.right() <= state.hits.workspace_scrollbar.x,
        "badge stays off the scrollbar"
    );
    let text = row_text(&buffer, rect.y, rect.x, rect.width);
    assert!(text.contains("+9+") && text.contains("◉¹"), "{text}");

    let outcome = click(&mut state, rect);
    assert!(matches!(
        methods(&outcome)[..],
        [Method::WorkspaceFocus(target)] if target.workspace_id == "ws_25"
    ));

    for (index, workspace) in projected.workspaces.iter_mut().enumerate() {
        workspace.focused = index == 24;
    }
    projected.focused_workspace_id = Some("ws_25".into());
    projected.revision += 1;
    let mut updated_surface = surface();
    updated_surface.projection_revision = projected.revision;
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(updated_surface);
    compose(&mut state, 106, 16);
    assert!(state
        .hits
        .workspaces
        .iter()
        .any(|hit| hit.workspace_id == "ws_25"));
}

#[test]
fn expanded_badge_only_claims_its_own_cells() {
    let mut config = Config::default();
    config.ui.sidebar.style = crate::config::SidebarStyleConfig::Zellij;
    config.ui.sidebar.spaces.rows = vec![vec![
        crate::config::SpaceSidebarToken::StateIcon,
        crate::config::SpaceSidebarToken::Workspace,
    ]];
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
    state.set_snapshot(Box::new(workspaces_snapshot(30, 0)));
    state.set_pane_surface(surface());
    compose(&mut state, 106, 16);
    let (rect, _) = state.hits.sidebar_overflow[0].clone();
    let row_hit = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.rect.y <= rect.y && rect.y < hit.rect.bottom())
        .map(|hit| (hit.rect, hit.workspace_id.clone()))
        .expect("a row under the badge");
    let point = Rect::new(row_hit.0.x + 1, rect.y, 1, 1);
    assert!(methods(&click(&mut state, point)).is_empty(), "a row press");
    let release = mouse(
        &mut state,
        MouseEventKind::Up(MouseButton::Left),
        point.x,
        point.y,
    );
    assert!(matches!(
        methods(&release)[..],
        [Method::WorkspaceFocus(target)] if target.workspace_id == row_hit.1
    ));
}

#[test]
fn expanded_agents_badge_focuses_and_scrolls_the_panel() {
    let mut statuses = vec![AgentStatus::Idle; 20];
    statuses[14] = AgentStatus::Blocked;
    let mut state = zellij(agents_snapshot(&statuses));
    compose(&mut state, 106, 20);
    let jump = SidebarJump::Pane {
        pane_id: "pane_15".into(),
        index: 14,
    };
    let rect = badge(&state, &jump);
    assert!(rect.y >= state.hits.agent_body.y);
    let outcome = click(&mut state, rect);
    assert!(matches!(
        methods(&outcome)[..],
        [Method::PaneFocus(target)] if target.pane_id == "pane_15"
    ));
    compose(&mut state, 106, 20);
    assert!(state
        .hits
        .agents
        .iter()
        .any(|(_, pane_id)| pane_id == "pane_15"));
}

#[test]
fn agent_panel_keeps_pending_labels_bright_and_dims_settled_ones() {
    let mut projected = agents_snapshot(&[AgentStatus::Working, AgentStatus::Idle]);
    projected.agents[0].focused = false;
    let mut state = zellij(projected.clone());
    let buffer = compose(&mut state, 106, 24);
    let palette = state.config.palette.clone();
    let label_cell = |pane_id: &str| {
        let rect = state
            .hits
            .agents
            .iter()
            .find(|(_, id)| id == pane_id)
            .map(|(rect, _)| *rect)
            .expect("agent row");
        let x = (rect.x..rect.right())
            .find(|x| buffer[(*x, rect.y)].symbol() == "c")
            .expect("workspace label");
        buffer[(x, rect.y)].clone()
    };
    let working = label_cell("pane_1");
    assert_eq!(working.fg, palette.text);
    assert!(working.modifier.contains(Modifier::BOLD));
    let idle = label_cell("pane_2");
    assert_eq!(idle.fg, palette.overlay0);
    assert!(!idle.modifier.contains(Modifier::BOLD));

    let mut upstream = shell(projected, crate::config::SidebarStyleConfig::Upstream);
    let buffer = compose(&mut upstream, 106, 24);
    let rect = upstream.hits.agents[1].0;
    let x = (rect.x..rect.right())
        .find(|x| buffer[(*x, rect.y)].symbol() == "c")
        .expect("workspace label");
    assert_eq!(
        buffer[(x, rect.y)].fg,
        palette.subtext0,
        "upstream unchanged"
    );
}

#[test]
fn mobile_agent_detail_drops_the_status_word() {
    for (style, expect_word) in [
        (crate::config::SidebarStyleConfig::Upstream, true),
        (crate::config::SidebarStyleConfig::Zellij, false),
    ] {
        let mut state = shell(agents_snapshot(&[AgentStatus::Working]), style);
        state.compose(44, 20).expect("mobile header");
        let switch = state.hits.mobile_switch;
        click(&mut state, switch);
        let frame = state.compose(44, 20).expect("mobile switcher");
        let text = frame
            .cells
            .iter()
            .map(|cell| cell.symbol.as_str())
            .collect::<String>();
        assert_eq!(text.contains("thinking"), expect_word, "{style:?}: {text}");
    }
}

#[test]
fn sidebar_scrollbars_use_heavier_glyphs() {
    for (style, track, thumb) in [
        (crate::config::SidebarStyleConfig::Upstream, "▕", "▕"),
        (crate::config::SidebarStyleConfig::Zellij, "┃", "█"),
    ] {
        let mut state = shell(workspaces_snapshot(30, 0), style);
        let buffer = compose(&mut state, 106, 16);
        let bar = state.hits.workspace_scrollbar;
        let glyphs: Vec<_> = (bar.y..bar.bottom())
            .map(|y| buffer[(bar.x, y)].symbol().to_owned())
            .collect();
        assert!(
            glyphs.iter().any(|glyph| glyph == track),
            "{style:?}: {glyphs:?}"
        );
        assert!(
            glyphs.iter().any(|glyph| glyph == thumb),
            "{style:?}: {glyphs:?}"
        );
    }
}

#[test]
fn workspace_drag_underlines_the_drop_row_without_hiding_it() {
    let mut projected = workspaces_snapshot(3, 0);
    for workspace in &mut projected.workspaces {
        workspace.branch = None;
    }
    let mut config = Config::default();
    config.ui.sidebar.style = crate::config::SidebarStyleConfig::Zellij;
    config.ui.sidebar.spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]];
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    compose(&mut state, 106, 24);
    let first = state.hits.workspaces[0].rect;
    let second = state.hits.workspaces[1].rect;
    let third = state.hits.workspaces[2].rect;
    assert_eq!(second.y, first.y + 1, "one-row cards abut");

    mouse(
        &mut state,
        MouseEventKind::Down(MouseButton::Left),
        third.x + 2,
        third.y,
    );
    mouse(
        &mut state,
        MouseEventKind::Drag(MouseButton::Left),
        first.x + 2,
        second.y,
    );
    let buffer = compose(&mut state, 106, 24);
    let marked = (first.y..=third.y)
        .find(|y| {
            buffer[(first.x + 1, *y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        })
        .expect("an underlined drop row");
    let text = row_text(&buffer, marked, first.x, first.width);
    assert!(text.contains("space-"), "the row keeps its text: {text}");
    assert!(!text.contains('─'));
}

#[test]
fn divider_label_is_clipped_to_the_rule_width_without_an_ellipsis() {
    let mut config = ClientShellConfig::from_config(&Config::default());
    config.agents.divider_label = Some("pinned ↑".into());
    let text = |config: &ClientShellConfig, width: u16| {
        crate::client::shell::sidebar_chrome::divider_rule_line(config, width)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
    };
    assert_eq!(text(&config, 8), "── pinne");
    assert_eq!(text(&config, 14), "── pinned ↑ ──");
    assert_eq!(text(&config, 1), "─");
    config.agents.divider_label = Some("固定".into());
    assert_eq!(
        text(&config, 6),
        "── 固─",
        "wide labels are clipped by cell width"
    );
}

fn three_tabs(focused: usize, revision: u64) -> ClientShellSnapshot {
    let mut snapshot = workspaces_snapshot(2, 0);
    let template = snapshot.tabs[0].clone();
    snapshot.tabs = (1..=3)
        .map(|n| ClientShellTab {
            tab_id: format!("tab_{n}"),
            workspace_id: if n == 3 { "ws_2" } else { "ws_1" }.into(),
            focused: n == focused,
            ..template.clone()
        })
        .collect();
    snapshot.focused_tab_id = Some(format!("tab_{focused}"));
    snapshot.revision = revision;
    snapshot
}

fn visit(state: &mut ClientShellState, tab: usize, revision: u64) -> Buffer {
    state.set_snapshot(Box::new(three_tabs(tab, revision)));
    let mut surface = surface();
    surface.projection_revision = revision;
    state.set_pane_surface(surface);
    compose(state, 106, 24)
}

fn focused_tab(outcome: &ClientShellInput) -> Option<String> {
    match methods(outcome)[..] {
        [Method::TabFocus(target)] => Some(target.tab_id.clone()),
        [] => None,
        ref other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn the_back_and_forward_buttons_walk_visited_tabs() {
    let mut state = zellij(three_tabs(1, 1));
    visit(&mut state, 2, 2);
    let buffer = visit(&mut state, 3, 3);
    let back = badge(&state, &SidebarJump::Back);
    let forward = badge(&state, &SidebarJump::Forward);
    let row = row_text(&buffer, back.y, 0, state.hits.sidebar_divider.x + 1);
    println!("[{row}]");
    assert!(row.contains(" spaces") && row.contains(&format!(" {BACK}  {FORWARD} ")));
    assert_eq!(focused_tab(&click(&mut state, forward)), None);
    assert_eq!(
        focused_tab(&click(&mut state, back)).as_deref(),
        Some("tab_2")
    );
    visit(&mut state, 2, 4);
    assert_eq!(
        focused_tab(&click(&mut state, back)).as_deref(),
        Some("tab_1")
    );
    assert_eq!(
        focused_tab(&click(&mut state, forward)).as_deref(),
        Some("tab_3")
    );
}

#[test]
fn a_server_reboot_clears_the_tab_trail() {
    let mut state = zellij(three_tabs(1, 1));
    state.set_snapshot(Box::new(three_tabs(2, 2)));
    let mut rebooted = three_tabs(2, 3);
    rebooted.boot_id = "boot-2".into();
    state.set_snapshot(Box::new(rebooted));
    assert!(state.tab_trail_step(true).is_none());
}

#[test]
fn upstream_style_has_no_back_and_forward_buttons() {
    let mut state = shell(
        three_tabs(1, 1),
        crate::config::SidebarStyleConfig::Upstream,
    );
    compose(&mut state, 106, 24);
    assert!(state.hits.sidebar_overflow.is_empty());
}

#[test]
fn back_and_forward_buttons_need_the_mouse_and_room() {
    let mut state = zellij(three_tabs(1, 1));
    state.config.mouse_capture = false;
    compose(&mut state, 106, 24);
    assert!(state.hits.sidebar_overflow.is_empty());
    let mut hits = ShellHitMap {
        workspace_body: Rect::new(0, 2, 12, 5),
        ..ShellHitMap::default()
    };
    state.config.mouse_capture = true;
    super::super::tab_trail::place_buttons(&state.config, &mut hits);
    assert!(hits.sidebar_overflow.is_empty());
}

#[test]
fn back_and_forward_buttons_show_where_they_lead() {
    let mut state = zellij(three_tabs(1, 1));
    visit(&mut state, 2, 2);
    let buffer = visit(&mut state, 3, 3);
    let back = badge(&state, &SidebarJump::Back);
    let forward = badge(&state, &SidebarJump::Forward);
    let palette = state.config.palette.clone();
    let glyph = |buffer: &Buffer, rect: Rect| buffer[(rect.x + 1, rect.y)].style();
    assert_eq!(glyph(&buffer, back).fg, Some(palette.text));
    assert_eq!(
        glyph(&buffer, forward).fg,
        Some(palette.surface1),
        "nowhere to go"
    );

    let moved = mouse(&mut state, MouseEventKind::Moved, back.x, back.y);
    assert!(moved.repaint);
    let buffer = compose(&mut state, 106, 24);
    assert_eq!(glyph(&buffer, back).bg, Some(palette.surface1));
    let below = row_text(&buffer, back.y + 1, 0, state.hits.sidebar_divider.x);
    assert!(below.ends_with("1 · space-1"), "{below:?}");
    let still = mouse(&mut state, MouseEventKind::Moved, back.x + 1, back.y);
    assert!(!still.repaint, "same button");

    // A button with nowhere to go doesn't light up or name a tab.
    mouse(&mut state, MouseEventKind::Moved, forward.x, forward.y);
    let buffer = compose(&mut state, 106, 24);
    assert_ne!(glyph(&buffer, forward).bg, Some(palette.surface1));
    assert_eq!(
        row_text(&buffer, back.y + 1, 0, state.hits.sidebar_divider.x).trim(),
        ""
    );
    let left = mouse(&mut state, MouseEventKind::Moved, 60, 10);
    assert!(left.repaint);
    assert_eq!(state.tab_trail_hover, None);
}

fn hover_shell(snapshot: ClientShellSnapshot) -> ClientShellState {
    let mut state = zellij(snapshot);
    state.config.tab_style = crate::config::TabStyleConfig::Zellij;
    compose(&mut state, 106, 24);
    state
}

fn tab_rect(state: &ClientShellState, tab_id: &str) -> Rect {
    state
        .hits
        .tabs
        .iter()
        .find(|(_, id)| id == tab_id)
        .map(|(rect, _)| *rect)
        .unwrap_or_else(|| panic!("no tab {tab_id}"))
}

#[test]
fn hovering_a_tab_lights_it_wedges_and_all() {
    let mut state = hover_shell(three_tabs(1, 1));
    let palette = state.config.palette.clone();
    let tab = tab_rect(&state, "tab_2");
    let before = compose(&mut state, 106, 24);
    let middle = (tab.x + tab.width / 2, tab.y);
    let base = before[middle].bg;
    assert_ne!(base, palette.surface1);

    assert!(mouse(&mut state, MouseEventKind::Moved, middle.0, middle.1).repaint);
    let lit = compose(&mut state, 106, 24);
    assert_eq!(lit[middle].bg, palette.surface1);
    for x in tab.left()..tab.right() {
        let cell = &lit[(x, tab.y)];
        assert!(
            cell.bg != base && cell.fg != base,
            "x={x} still has the old tile colour"
        );
    }
    let still = mouse(&mut state, MouseEventKind::Moved, tab.x, tab.y);
    assert!(!still.repaint, "same tab");

    assert!(mouse(&mut state, MouseEventKind::Moved, 60, 10).repaint);
    assert_eq!(compose(&mut state, 106, 24)[middle].bg, base);
}

#[test]
fn the_focused_tab_space_and_agent_do_not_light_up() {
    let mut snapshot = three_tabs(1, 1);
    snapshot.agents = agents_snapshot(&[AgentStatus::Working, AgentStatus::Idle]).agents;
    let mut state = hover_shell(snapshot);
    let focused_tab = tab_rect(&state, "tab_1");
    let focused_space = state.hits.workspaces[0].rect;
    let focused_agent = state.hits.agents[0].0;
    for rect in [focused_tab, focused_space, focused_agent] {
        let moved = mouse(&mut state, MouseEventKind::Moved, rect.x + 1, rect.y);
        assert!(!moved.repaint, "{rect:?}");
        assert_eq!(state.chrome_hover, None);
    }

    let palette = state.config.palette.clone();
    for rect in [state.hits.workspaces[1].rect, state.hits.agents[1].0] {
        assert!(mouse(&mut state, MouseEventKind::Moved, rect.x + 1, rect.y).repaint);
        let buffer = compose(&mut state, 106, 24);
        assert_eq!(buffer[(rect.right() - 1, rect.y)].bg, palette.surface1);
    }
}

#[test]
fn hover_waits_while_a_menu_is_open_or_the_window_is_away() {
    let mut state = hover_shell(three_tabs(1, 1));
    let tab = tab_rect(&state, "tab_2");
    mouse(&mut state, MouseEventKind::Moved, tab.x + 1, tab.y);
    assert!(state.chrome_hover.is_some());

    let lost = state.handle_raw_events(vec![RawInputEvent::OuterFocusLost]);
    assert!(lost.repaint);
    assert_eq!(state.chrome_hover, None);
    compose(&mut state, 106, 24);
    assert_eq!(state.chrome_hover, None, "no pointer after focus loss");

    state.handle_raw_events(vec![RawInputEvent::OuterFocusGained]);
    state.toggle_global_menu();
    mouse(&mut state, MouseEventKind::Moved, tab.x + 1, tab.y);
    assert_eq!(state.chrome_hover, None);
}

#[test]
fn upstream_styles_have_no_chrome_hover() {
    let mut state = shell(
        three_tabs(1, 1),
        crate::config::SidebarStyleConfig::Upstream,
    );
    compose(&mut state, 106, 24);
    let row = state.hits.workspaces[1].rect;
    let tab = state.hits.tabs[1].0;
    for (x, y) in [(row.x + 1, row.y), (tab.x + 1, tab.y)] {
        mouse(&mut state, MouseEventKind::Moved, x, y);
        assert_eq!(state.chrome_hover, None);
    }
}

fn header_with_badge(label: &str, width: u16) -> (String, ClientShellState, Buffer) {
    let mut state = zellij(three_tabs(1, 1));
    state.config.sidebar_badge = label.into();
    state.sidebar_width = width;
    let buffer = compose(&mut state, 106, 24);
    let y = state.hits.workspace_body.y - 2;
    let row = row_text(&buffer, y, 0, state.hits.workspace_body.right());
    (row, state, buffer)
}

#[test]
fn the_name_badge_sits_left_of_the_back_button_in_the_accent() {
    let (row, state, buffer) = header_with_badge("GRAILZEE", 26);
    let back = badge(&state, &SidebarJump::Back);
    assert!(
        row.contains(&format!(" GRAILZEE  {BACK}  {FORWARD} ")),
        "{row:?}"
    );
    assert!(row.starts_with(" spaces "), "{row:?}");
    let palette = &state.config.palette;
    let cell = &buffer[(back.x - 1, back.y)];
    assert_eq!(cell.bg, palette.accent);
    assert_ne!(buffer[(back.x, back.y)].bg, palette.accent);
    assert_ne!(buffer[(back.x - 11, back.y)].bg, palette.accent);
}

#[test]
fn the_name_badge_truncates_then_hides_as_the_sidebar_narrows() {
    for width in 8..40 {
        let (row, state, buffer) = header_with_badge("GRAILZEE", width);
        assert!(row.starts_with(" spaces"), "{width}: {row:?}");
        let y = state.hits.workspace_body.y - 2;
        let filled = (0..state.hits.workspace_body.right())
            .filter(|x| buffer[(*x, y)].bg == state.config.palette.accent)
            .count();
        assert!(
            filled == 0 || (6..=10).contains(&filled),
            "{width}: {row:?}"
        );
        assert_eq!(row.contains("GRAILZEE"), filled == 10, "{width}: {row:?}");
        assert_eq!(row.contains('…'), (6..10).contains(&filled), "{width}");
    }
}

#[test]
fn an_empty_name_badge_or_the_upstream_style_draws_nothing() {
    let (blank, state, _) = header_with_badge("  ", 26);
    assert_eq!(blank, header_with_badge("", 26).0);
    assert!(state.config.sidebar_badge.trim().is_empty());
    let mut state = shell(
        three_tabs(1, 1),
        crate::config::SidebarStyleConfig::Upstream,
    );
    state.config.sidebar_badge = "work".into();
    let buffer = compose(&mut state, 106, 24);
    let y = state.hits.workspace_body.y - 2;
    let row = row_text(&buffer, y, 0, state.hits.workspace_body.right());
    assert!(!row.contains("work"), "{row:?}");
}
