//! Drawing the session screen.

use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use super::markdown::{MarkdownKind, MarkdownLine};
use super::sidebar::{build_sidebar_rows, clamp_sidebar_selection, SidebarRow};
use super::timeline::{
    busy_status_label, entry_at_row, entry_display_lines, entry_is_boxed, entry_span,
    format_time_of_day, height_of, is_error_timeline_entry, scroll_to_reveal, timeline_entries,
    timeline_entry_visibility, timeline_label, timeline_viewport, tool_inline_summary,
    TimelineEntry, TimelineHit, CONTENT_X, RAIL_COL, TIME_COL,
};
use super::{
    compute_session_layout, prompt_layout_metrics, Focus, Mode, OverlayKind, PromptMode,
    SessionLayout, State,
};
use crate::config::Config;
use crate::state::{LogKind, Project, Session, INLINE_STREAM_META};
use crate::theme::{Palette, Skin};
use crate::ui::pane::Pane;
use crate::ui::text::{clip_codepoints, width, width_of_all};
use crate::ui::widgets::{fill_bg, hline};
use crate::ui::{bg_only, st, stb};

/// Where the terminal cursor should sit after a frame, if anywhere.
pub type CursorPos = Option<(u16, u16)>;

/// Colours and box treatment for one timeline entry kind.
struct Visual {
    dot: ratatui::style::Color,
    label_fg: ratatui::style::Color,
    body_fg: ratatui::style::Color,
    card_bg: ratatui::style::Color,
    border: ratatui::style::Color,
    boxed: bool,
    italic: bool,
}

fn visual_for(entry: &TimelineEntry, p: &Palette) -> Visual {
    // `boxed` always comes from `entry_is_boxed` so the measuring and painting
    // sides cannot drift apart; only the colours vary per kind here.
    let boxed = entry_is_boxed(entry.kind);
    if is_error_timeline_entry(entry) {
        return Visual {
            dot: p.err,
            label_fg: p.err,
            body_fg: p.text,
            card_bg: p.terminal_bg,
            border: p.terminal_border,
            boxed,
            italic: false,
        };
    }
    match entry.kind {
        LogKind::User => Visual {
            dot: p.text,
            label_fg: p.dim,
            body_fg: p.text,
            card_bg: p.surface,
            border: p.border,
            boxed,
            italic: false,
        },
        LogKind::Agent => Visual {
            dot: p.live,
            label_fg: p.live,
            body_fg: p.text,
            card_bg: p.terminal_bg,
            border: p.terminal_border,
            boxed,
            italic: false,
        },
        LogKind::Tool => Visual {
            dot: p.accent_purple,
            label_fg: p.accent_purple,
            body_fg: p.dim,
            card_bg: p.bg,
            border: p.border,
            boxed,
            italic: false,
        },
        LogKind::Complete => Visual {
            dot: p.live,
            label_fg: p.live,
            body_fg: p.text,
            card_bg: p.surface_select,
            border: p.border,
            boxed,
            italic: false,
        },
        LogKind::Reasoning => Visual {
            dot: p.muted,
            label_fg: p.dim,
            body_fg: p.muted,
            card_bg: p.bg,
            border: p.border,
            boxed,
            italic: true,
        },
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    root: &mut Pane<'_>,
    cfg: &Config,
    skin: &Skin,
    state: &mut State,
    session: &Session,
    projects: &[Project],
    sessions: &[Session],
    busy: bool,
    tick: u32,
) -> CursorPos {
    fill_bg(root, skin.p.bg);
    // Cleared up front so a frame that never reaches draw_timeline (collapsed
    // main pane, tiny terminal) cannot leave a stale hit map behind.
    state.timeline_hits = None;

    // Two passes: the prompt's height depends on how the text wraps, which
    // depends on the width the prompt gets. Measure with hard lines first.
    let hard_lines = super::composer::prompt_line_count(&state.prompt);
    let prelim = compute_session_layout(
        root.width(),
        root.height(),
        state.inspector_open,
        state.wants_prompt_context(),
        hard_lines,
    );
    let wrap_w = prompt_input_width(prelim.main_w, state);
    let visual_lines = super::composer::prompt_visual_line_count(&state.prompt, wrap_w);
    let l = compute_session_layout(
        root.width(),
        root.height(),
        state.inspector_open,
        state.wants_prompt_context(),
        visual_lines,
    );

    {
        let mut bar = root.child(0, 0, root.width(), l.top_h);
        draw_topbar(&mut bar, skin, session);
    }
    {
        let mut foot = root.child(0, l.footer_y, root.width(), l.footer_h);
        draw_footer(&mut foot, cfg, skin, state, busy);
    }

    if l.sidebar_w > 0 {
        let mut side = root.child(0, l.workspace_y, l.sidebar_w, l.workspace_h);
        draw_sidebar(&mut side, skin, state, session, projects, sessions);
    }
    if l.main_w > 0 && l.main_content_h > 0 {
        let mut main = root.child(l.main_x, l.workspace_y, l.main_w, l.main_content_h);
        draw_main(&mut main, skin, state, session, busy, tick);
    }
    if l.inspector_w > 0 {
        let mut ins = root.child(l.inspector_x, l.workspace_y, l.inspector_w, l.workspace_h);
        draw_inspector(&mut ins, skin, session, busy);
    }

    if l.prompt_h > 0 && l.main_w > 0 {
        let cursor = {
            let mut prompt = root.child(l.main_x, l.prompt_y, l.main_w, l.prompt_h);
            draw_prompt(&mut prompt, skin, state, &l)
        };
        if state
            .overlay
            .as_ref()
            .is_some_and(|o| o.kind == OverlayKind::ModelPicker)
        {
            draw_model_picker(root, skin, state, session, &l);
            // The overlay's query strip owns typing; no composer cursor.
            return None;
        }
        return cursor;
    }
    None
}

/// The `/model` dropdown, anchored on top of the composer card.
fn draw_model_picker(
    root: &mut Pane<'_>,
    skin: &Skin,
    state: &mut State,
    session: &Session,
    l: &SessionLayout,
) {
    let p = &skin.p;
    let query = match state.overlay.as_ref() {
        Some(o) => o.query.as_str().to_string(),
        None => return,
    };
    let candidates: Vec<super::ModelOption> =
        super::filter_model_options(&state.model_options, &query)
            .into_iter()
            .cloned()
            .collect();
    // Clamp before drawing so the highlight and Enter agree on the row.
    if let Some(o) = state.overlay.as_mut() {
        o.selected = o.selected.min(candidates.len().saturating_sub(1) as u32);
    }
    let selected = state.overlay.as_ref().map_or(0, |o| o.selected) as usize;

    let w = l.main_w.saturating_sub(8).min(56);
    let space_above = l.prompt_y.saturating_sub(l.workspace_y);
    // Top border + query strip + rows + bottom border.
    let h = (candidates.len().max(1) as u16 + 3).min(space_above);
    if w < 20 || h < 4 {
        return;
    }
    let x = l.main_x + 4;
    let y = l.prompt_y - h;

    let mut pane = root.child(x, y, w, h);
    fill_bg(&mut pane, p.surface);
    crate::ui::widgets::rounded_border(&mut pane, p.border, p.surface);

    if query.is_empty() {
        pane.print(
            &[
                Span::styled("⌕ ", stb(p.text, p.surface)),
                Span::styled("Type to filter models…", st(p.label, p.surface)),
            ],
            2,
            1,
        );
    } else {
        pane.print(
            &[
                Span::styled("⌕ ", stb(p.text, p.surface)),
                Span::styled(query.as_str(), st(p.text, p.surface)),
            ],
            2,
            1,
        );
    }

    if candidates.is_empty() {
        // A catalog can run to hundreds of rows, so typing to narrow it is the
        // normal path; blaming the backend for a query that matches nothing
        // would read as "this agent has no models at all".
        let message = if query.trim().is_empty() {
            format!("No models for backend '{}'", session.backend)
        } else {
            format!("No {} models matching '{}'", session.backend, query.trim())
        };
        pane.print(
            &[Span::styled(
                clip_codepoints(&message, w.saturating_sub(4)).to_string(),
                st(p.dim, p.surface).add_modifier(Modifier::ITALIC),
            )],
            2,
            2,
        );
        return;
    }

    // Window the list so the highlighted row stays visible in short popups.
    let visible = (h - 3) as usize;
    let start = selected.saturating_sub(visible.saturating_sub(1));
    for (row, i) in (start..candidates.len().min(start + visible)).enumerate() {
        let m = &candidates[i];
        let row_y = 2 + row as u16;
        let is_sel = i == selected;
        let bg = if is_sel { p.surface_select } else { p.surface };
        if is_sel {
            for cx in 1..w.saturating_sub(1) {
                pane.write_cell(cx, row_y, " ", bg_only(bg));
            }
        }
        let marker = if is_sel { "› " } else { "  " };
        pane.print(&[Span::styled(marker, st(p.text, bg))], 2, row_y);
        let mut name_spans = vec![Span::styled(m.label.as_str(), stb(p.text, bg))];
        // pi and opencode ids are `provider/<label>`; repeating them next to
        // the label is noise (the provider already leads the description). The
        // idless row is the "still loading" placeholder.
        if !m.id.is_empty() && !m.id.ends_with(m.label.as_str()) {
            name_spans.push(Span::styled(format!("  {}", m.id), st(p.dim, bg)));
        }
        let name_x = pane.print(&name_spans, 4, row_y);
        // Right edge holds the current-model check; keep the text clear of it.
        let right_limit = w.saturating_sub(5);
        if right_limit > name_x + 4 {
            pane.print(
                &[Span::styled(
                    clip_codepoints(&m.description, right_limit - name_x - 2).to_string(),
                    st(p.label, bg),
                )],
                name_x + 2,
                row_y,
            );
        }
        if !m.id.is_empty() && super::model_matches(&m.id, &session.model) {
            pane.print(
                &[Span::styled(skin.g.check, st(p.live, bg))],
                w.saturating_sub(3),
                row_y,
            );
        }
    }
}

/// Columns the composer's text area gets, given the actions cluster.
fn prompt_input_width(main_w: u16, state: &State) -> u16 {
    let card_w = main_w.saturating_sub(8);
    let inner_w = card_w.saturating_sub(4);
    inner_w.saturating_sub(2 + prompt_actions_width(inner_w, state))
}

/// The mode/plan/run pills, or nothing at all when the composer is narrow.
fn prompt_actions_width(inner_width: u16, state: &State) -> u16 {
    if inner_width <= 38 {
        return 0;
    }
    let mode = mode_label(state);
    let plan = prompt_mode_label(state);
    width(mode) + 2 + width(plan) + 2 + width(" Run ↵ ")
}

fn mode_label(state: &State) -> &'static str {
    match state.mode {
        Mode::Insert => " INSERT ",
        Mode::Normal => " NORMAL ",
    }
}

fn prompt_mode_label(state: &State) -> &'static str {
    match state.prompt_mode {
        PromptMode::Build => " BUILD ",
        PromptMode::Plan => " PLAN ",
    }
}

fn prompt_accent(state: &State, p: &Palette) -> ratatui::style::Color {
    match state.prompt_mode {
        PromptMode::Build => p.text,
        PromptMode::Plan => p.warn,
    }
}

fn draw_topbar(bar: &mut Pane<'_>, skin: &Skin, session: &Session) {
    fill_bg(bar, skin.p.surface);
    if bar.height() == 0 {
        return;
    }
    let p = &skin.p;
    let row = if bar.height() > 1 { 1 } else { 0 };
    let dot = format!("{} ", skin.g.dot_filled);
    bar.print(
        &[
            Span::styled(dot, st(p.text, p.surface)),
            Span::styled("atelier", stb(p.text, p.surface)),
            Span::styled("  /agents", st(p.muted, p.surface)),
            Span::styled("   Workspace / ", st(p.dim, p.surface)),
            Span::styled(&*session.project_id, stb(p.text, p.surface)),
        ],
        2,
        row,
    );
    let model = [Span::styled(&*session.model, st(p.muted, p.surface))];
    bar.print_right(&model, 0, width(&session.model) + 2);
    hline(bar, bar.height() - 1, p.border, p.surface);
}

fn draw_footer(foot: &mut Pane<'_>, cfg: &Config, skin: &Skin, state: &State, busy: bool) {
    fill_bg(foot, skin.p.surface);
    if foot.height() == 0 {
        return;
    }
    let p = &skin.p;
    hline(foot, 0, p.border, p.surface);
    let row = if foot.height() > 1 { 1 } else { 0 };

    let new_session = cfg
        .first_display_scoped(crate::config::Scope::Session, crate::config::Action::NewSession)
        .unwrap_or("ctrl+n")
        .to_string();

    let hint = match (state.mode, state.focus, busy) {
        (Mode::Normal, Focus::Sidebar, _) => {
            "[j/k] agents    [enter] open    [/] search    [a] new agent    [c] clear    [d] delete    [i] insert".to_string()
        }
        (Mode::Insert, _, true) => {
            "[esc] normal    [esc esc] cancel request    [enter] run    [ctrl+j] newline    [ctrl+h] agents    [ctrl+u/d] scroll".to_string()
        }
        (Mode::Insert, _, false) => {
            "[esc] normal    [ctrl+c] normal    [enter] run    [ctrl+j] newline    [ctrl+h] agents    [ctrl+u/d] scroll".to_string()
        }
        (Mode::Normal, Focus::Timeline, _) => {
            "[j/k] rows    [o] expand    [h] agents    [/] search    [i] insert    [esc] back".to_string()
        }
        (Mode::Normal, _, _) => format!(
            "[h] agents    [/] search    [j/k] move    [i] insert    [enter] open    [{new_session}] new session    [esc] back"
        ),
    };
    foot.print(&[Span::styled(hint, st(p.dim, p.surface))], 2, row);

    let dot = format!(" {}", skin.g.dot_filled);
    let right = [
        Span::styled("connected", st(p.dim, p.surface)),
        Span::styled(dot, st(p.live, p.surface)),
    ];
    let w = width_of_all(right.iter().map(|s| s.content.as_ref()));
    foot.print_right(&right, row, w + 2);
}

fn draw_sidebar(
    side: &mut Pane<'_>,
    skin: &Skin,
    state: &mut State,
    current: &Session,
    projects: &[Project],
    sessions: &[Session],
) {
    fill_bg(side, skin.p.bg);
    let p = &skin.p;

    let query = state.sidebar_query.as_str().trim().to_string();
    let query = if state.sidebar_search_active { query } else { String::new() };
    let rows = build_sidebar_rows(projects, sessions, &query, &state.collapsed_projects);
    clamp_sidebar_selection(&mut state.sidebar_selected, &rows);

    side.print(&[Span::styled("Projects", stb(p.dim, p.bg))], 2, 2);
    if side.width() > 12 {
        let x = side.width() - 9;
        side.print(&[Span::styled(" + new ", st(p.text, p.surface_select))], x, 2);
    }

    // Search strip.
    let inner_w = side.width().saturating_sub(4);
    if inner_w > 0 {
        let mut box_ = side.child(2, 4, inner_w, 1);
        fill_bg(&mut box_, p.surface);
        if state.sidebar_search_active {
            box_.print(&[Span::styled("⌕ ", stb(p.text, p.surface))], 1, 0);
            let q = state.sidebar_query.as_str();
            box_.print(&[Span::styled(q, st(p.text, p.surface))], 3, 0);
        } else {
            box_.print(
                &[Span::styled("⌕ Search sessions…  /", st(p.label, p.surface))],
                1,
                0,
            );
        }
    }

    let mut y: u16 = 6;
    let mut selectable_seen: u32 = 0;
    for row in &rows {
        if y >= side.height().saturating_sub(1) {
            break;
        }
        match row {
            SidebarRow::Project {
                name,
                path,
                active_sessions,
                expanded,
                ..
            } => {
                let chevron = if *expanded {
                    format!("{} ", skin.g.chevron_down)
                } else {
                    format!("{} ", skin.g.chevron_right)
                };
                side.print(
                    &[
                        Span::styled(chevron, st(p.dim, p.bg)),
                        Span::styled(name.clone(), stb(p.text, p.bg)),
                    ],
                    2,
                    y,
                );
                let pill = format!("{active_sessions} agent{}", if *active_sessions == 1 { "" } else { "s" });
                let pw = width(&pill);
                if side.width() > pw + 5 {
                    let x = side.width() - pw - 3;
                    side.print(&[Span::styled(pill, st(p.text, p.surface_select))], x, y);
                    let path_x = (5 + width(name)).min(side.width());
                    let limit = side.width().saturating_sub(pw + 5);
                    if limit > path_x {
                        side.print(
                            &[Span::styled(
                                clip_codepoints(path, limit - path_x),
                                st(p.label, p.bg),
                            )],
                            path_x,
                            y,
                        );
                    }
                }
            }
            SidebarRow::Session {
                session_id,
                label,
                preview,
                running,
            } => {
                let is_current = *session_id == current.id;
                let hovered = selectable_seen == state.sidebar_selected
                    && state.mode == Mode::Normal
                    && state.focus == Focus::Sidebar;
                selectable_seen += 1;

                let bg = if is_current {
                    p.surface_select
                } else if hovered {
                    p.surface
                } else {
                    p.bg
                };
                for x in 1..side.width().saturating_sub(1) {
                    side.write_cell(x, y, " ", bg_only(bg));
                }
                let (marker, marker_fg) = if is_current {
                    ("▌ ", p.accent_purple)
                } else if hovered {
                    ("› ", p.text)
                } else {
                    ("  ", bg)
                };
                side.print(&[Span::styled(marker, st(marker_fg, bg))], 2, y);
                let dot_fg = if *running { p.live } else { p.inactive };
                side.print(
                    &[Span::styled(format!("{} ", skin.g.dot_filled), st(dot_fg, bg))],
                    4,
                    y,
                );
                let label_fg = if is_current || hovered { p.text } else { p.muted };
                side.print(&[Span::styled(label.clone(), st(label_fg, bg))], 6, y);

                let preview_x = (6 + width(label) + 2).min(side.width());
                let avail = side.width().saturating_sub(preview_x + 2);
                if avail > 0 {
                    side.print(
                        &[Span::styled(
                            clip_codepoints(preview, avail),
                            st(if is_current { p.text } else { p.muted }, bg),
                        )],
                        preview_x,
                        y,
                    );
                }
            }
        }
        y += 1;
    }

    // Right edge rule.
    if side.width() > 0 {
        let x = side.width() - 1;
        for row in 0..side.height() {
            side.write_cell(x, row, "│", st(p.border, p.bg));
        }
    }
}

fn draw_main(
    main: &mut Pane<'_>,
    skin: &Skin,
    state: &mut State,
    session: &Session,
    busy: bool,
    tick: u32,
) {
    fill_bg(main, skin.p.bg);
    let p = &skin.p;
    let header_h = if main.height() >= 8 { 6 } else { 5.min(main.height()) };
    {
        let mut head = main.child(0, 0, main.width(), header_h);
        fill_bg(&mut head, p.bg);
        head.print(&[Span::styled("SESSION", stb(p.label, p.bg))], 4, 1);

        let send = format!(" Send task {} ", skin.g.enter_key);
        let buttons = [
            Span::styled(" Pause ", st(p.text, p.surface_select)),
            Span::styled("  ", bg_only(p.bg)),
            Span::styled(send, stb(p.bg, p.text)),
        ];
        let btn_w = width_of_all(buttons.iter().map(|s| s.content.as_ref()));
        head.print_right(&buttons, 2, btn_w + 4);

        let title_w = if head.width() > btn_w + 10 {
            head.width() - btn_w - 10
        } else {
            head.width().saturating_sub(8)
        };
        head.print(
            &[Span::styled(
                clip_codepoints(&session.title, title_w),
                stb(p.text, p.bg),
            )],
            4,
            2,
        );
        let meta = format!(
            "model {}    branch {}    tokens {}",
            session.model,
            session.branch,
            crate::ui::text::tokens_format(session.tokens)
        );
        head.print(
            &[Span::styled(
                clip_codepoints(&meta, head.width().saturating_sub(8)),
                st(p.dim, p.bg),
            )],
            4,
            4,
        );
        if head.height() > 0 {
            let last = head.height() - 1;
            hline(&mut head, last, p.border, p.bg);
        }
    }

    let tl_h = main.height().saturating_sub(header_h);
    if tl_h == 0 {
        return;
    }
    let mut tl = main.child(0, header_h, main.width(), tl_h);
    draw_timeline(&mut tl, skin, state, session, busy, tick);
}

fn draw_timeline(
    tl: &mut Pane<'_>,
    skin: &Skin,
    state: &mut State,
    session: &Session,
    busy: bool,
    tick: u32,
) {
    state.timeline_hits = None;
    if tl.height() < 4 {
        return;
    }
    let p = &skin.p;
    // Geometry first: an expanded tool row's body is built at the width it will
    // be drawn at, so `content_w` has to be known before the entries are.
    let content_w = tl.width().saturating_sub(CONTENT_X + 4);
    let entries = timeline_entries(&session.log, &state.expanded_tools, content_w);

    tl.print(
        &[
            Span::styled("Activity", stb(p.text, p.bg)),
            Span::styled("  ", bg_only(p.bg)),
            Span::styled(entries.len().to_string(), st(p.label, p.bg)),
        ],
        4,
        1,
    );
    let tabs = [
        Span::styled(" Log ", stb(p.text, p.surface_select)),
        Span::styled(" Diff ", st(p.dim, p.surface)),
        Span::styled(" Files ", st(p.dim, p.surface)),
    ];
    let tabs_w = width_of_all(tabs.iter().map(|s| s.content.as_ref()));
    tl.print_right(&tabs, 1, tabs_w + 4);
    hline(tl, 2, p.border, p.bg);

    if content_w < 10 {
        return;
    }
    let viewport_h = tl.height() - 4;
    let loader_h = if busy && viewport_h > 1 {
        2
    } else if busy && viewport_h > 0 {
        1
    } else {
        0
    };
    let entries_h = viewport_h - loader_h;

    // Measured once and reused by the total, the reveal and the draw loop, so
    // the three cannot disagree about where a row starts.
    let heights: Vec<u16> = entries.iter().map(|e| height_of(e, content_w)).collect();
    let total_h = heights.iter().enumerate().fold(0u16, |acc, (i, h)| {
        let acc = acc.saturating_add(*h);
        // A blank row separates entries, but never trails the last one.
        if i + 1 < heights.len() {
            acc.saturating_add(1)
        } else {
            acc
        }
    });
    super::timeline::clamp_timeline_scroll_rows(&mut state.scroll, total_h, entries_h);

    update_timeline_selection(state, &entries, content_w, total_h, entries_h);
    let vp = timeline_viewport(total_h, entries_h, state.scroll);

    // Position indicator.
    if entries.len() > 1 && tl.width() > tabs_w + 16 {
        let pos = if state.scroll == 0 {
            "latest".to_string()
        } else {
            format!("{}/{}", vp.bottom, total_h)
        };
        let x = tl.width().saturating_sub(tabs_w + width(&pos) + 6);
        tl.print(&[Span::styled(pos, st(p.label, p.bg))], x, 1);
    }

    {
        let mut body = tl.child(0, 4, tl.width(), entries_h);
        state.timeline_hits = Some(TimelineHit {
            body: body.area(),
            vp,
            content_w,
        });
        let selectable = state.mode == Mode::Normal && state.focus == Focus::Timeline;
        let mut row: u16 = 0;
        for (i, entry) in entries.iter().enumerate() {
            let block_h = heights[i];
            if let Some(vis) = timeline_entry_visibility(row, block_h, vp) {
                let mut block = body.child(0, vis.draw_y, body.width(), vis.height);
                let selected = selectable && state.timeline_selected == Some(i);
                draw_entry(
                    &mut block,
                    skin,
                    entry,
                    session,
                    content_w,
                    vis.clip_top,
                    block_h,
                    selected,
                );
            }
            row = row.saturating_add(block_h);
            if i + 1 < entries.len() {
                row = row.saturating_add(1);
            }
        }
    }

    if loader_h > 0 {
        let mut loader = tl.child(0, 4 + entries_h, tl.width(), loader_h);
        let row = if loader.height() > 1 { 1 } else { 0 };
        for r in 0..loader.height() {
            let glyph = if r == row { skin.g.dot_filled } else { "│" };
            let color = if r == row { p.live } else { p.inactive };
            loader.write_cell(RAIL_COL, r, glyph, st(color, p.bg));
        }
        let label = if session.backend.is_empty() {
            "agent"
        } else {
            &session.backend
        };
        loader.print(
            &[
                Span::styled(label, stb(p.live, p.bg)),
                Span::styled("  ", bg_only(p.bg)),
                Span::styled(busy_status_label(true, tick), st(p.dim, p.bg)),
            ],
            CONTENT_X,
            row,
        );
    }
}

/// Establish, clamp and reveal the timeline selection for this frame.
///
/// The selection is deliberately *not* defaulted to the newest entry: someone
/// who has scrolled back through history and then focuses the timeline would
/// have the viewport yanked to the bottom. It starts from whatever is already
/// on screen instead, which never moves the view.
fn update_timeline_selection(
    state: &mut State,
    entries: &[TimelineEntry],
    content_w: u16,
    total_h: u16,
    entries_h: u16,
) {
    if entries.is_empty() {
        state.timeline_selected = None;
        state.timeline_reveal = false;
        return;
    }
    if state.focus == Focus::Timeline && state.timeline_selected.is_none() {
        let vp = timeline_viewport(total_h, entries_h, state.scroll);
        state.timeline_selected =
            Some(entry_at_row(entries, content_w, vp.top).unwrap_or(entries.len() - 1));
    }
    // The tail can shrink as entries merge, so a held index must be re-clamped.
    if let Some(sel) = state.timeline_selected {
        state.timeline_selected = Some(sel.min(entries.len() - 1));
    }

    if !state.timeline_reveal {
        return;
    }
    state.timeline_reveal = false;
    // Expanding a row grows the content above the bottom anchor, pushing the
    // row itself out of view — so a toggle reveals as well as a move does.
    if let Some((start, h)) = state
        .timeline_selected
        .and_then(|sel| entry_span(entries, content_w, sel))
    {
        state.scroll = scroll_to_reveal(total_h, entries_h, state.scroll, start, h);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_entry(
    block: &mut Pane<'_>,
    skin: &Skin,
    entry: &TimelineEntry,
    session: &Session,
    content_w: u16,
    clip_top: u16,
    full_h: u16,
    selected: bool,
) {
    let p = &skin.p;
    let v = visual_for(entry, p);
    // The selection tints the label row only, so cards and their borders — laid
    // out by `height_of` — are untouched by it.
    let row_bg = if selected { p.surface_select } else { p.bg };

    // The selection tint goes down before anything else, so the rail dot and
    // the label are painted on top of it rather than erased by it.
    if selected && clip_top == 0 {
        for cx in TIME_COL..block.width() {
            block.write_cell(cx, 0, " ", bg_only(row_bg));
        }
    }

    // Rail.
    for r in 0..block.height() {
        let absolute = clip_top + r;
        let (glyph, color, bg) = if absolute == 0 {
            (skin.g.dot_filled, v.dot, row_bg)
        } else {
            ("│", p.inactive, p.bg)
        };
        block.write_cell(RAIL_COL, r, glyph, st(color, bg));
    }

    // Label row.
    if clip_top == 0 {
        if selected {
            block.write_cell(
                CONTENT_X - 2,
                0,
                skin.g.chevron_right,
                st(p.accent_purple, row_bg),
            );
        }
        block.print(
            &[Span::styled(
                format_time_of_day(entry.timestamp_ms),
                st(p.label, row_bg),
            )],
            TIME_COL,
            0,
        );
        let label = timeline_label(entry.kind, &session.backend);
        let mut x = block.print(&[Span::styled(label, stb(v.label_fg, row_bg))], CONTENT_X, 0);

        if entry.kind == LogKind::Tool {
            draw_tool_label_row(block, skin, entry, &v, x, row_bg);
        } else if !entry.meta.is_empty() && entry.meta != INLINE_STREAM_META {
            // `stream_chunk` is the coalescing marker, not something the user
            // needs told beside every streamed reply.
            let meta_fg = if is_error_timeline_entry(entry) {
                p.err
            } else {
                p.dim
            };
            x = block.print(&[Span::styled("  · ", st(p.border, row_bg))], x, 0);
            block.print(&[Span::styled(&*entry.meta, st(meta_fg, row_bg))], x, 0);
        }
    }

    // A collapsed tool row is the whole row; only an expanded one has a body.
    if entry.kind == LogKind::Tool && !entry.expanded {
        return;
    }

    // Body.
    let (body_x, body_w, body_top) = if v.boxed {
        (CONTENT_X + 3, content_w.saturating_sub(6), 2u16)
    } else {
        (CONTENT_X, content_w, 1u16)
    };

    if v.boxed {
        let card_top = 1i32 - clip_top as i32;
        let card_h = full_h.saturating_sub(1);
        let mut card = block.child(
            CONTENT_X,
            card_top.max(0) as u16,
            content_w,
            block.height().saturating_sub(card_top.max(0) as u16),
        );
        fill_bg(&mut card, v.card_bg);
        draw_clipped_card_border(&mut card, v.border, v.card_bg, clip_top, card_h);
        if full_h > 2 && clip_top <= 1 {
            card.write_cell(1, 1u16.saturating_sub(clip_top), "▌", st(v.dot, v.card_bg));
        }
    }

    // Attachment chips sit at the top of the card, then a padding row, then
    // the text — `height_of` reserves these rows.
    let attachment_rows = if entry.kind == LogKind::User {
        super::timeline::measure_attachment_rows(&entry.attachments, body_w)
    } else {
        0
    };
    if attachment_rows > 0 {
        draw_timeline_attachment_chips(block, skin, entry, body_x, body_w, body_top, clip_top);
    }
    let text_top = body_top + attachment_rows + u16::from(attachment_rows > 0);

    let lines = entry_display_lines(entry, body_w);
    let start = clip_top.saturating_sub(text_top) as usize;
    let first_row = text_top.saturating_sub(clip_top);
    let mut r = first_row;
    for line in lines.iter().skip(start) {
        if r >= block.height() {
            break;
        }
        draw_markdown_line(block, skin, line, body_x, r, body_w, &v);
        r += 1;
    }
}

/// A tool row's summary, and the badge announcing what expanding it would show.
///
/// The badge is right-aligned so the counts land in a stable column the eye can
/// scan, with the variable-length summary clipping against it rather than
/// pushing it around. A row with nothing to expand reserves nothing and draws
/// exactly as it did before any of this existed.
fn draw_tool_label_row(
    block: &mut Pane<'_>,
    skin: &Skin,
    entry: &TimelineEntry,
    v: &Visual,
    x: u16,
    row_bg: ratatui::style::Color,
) {
    let p = &skin.p;
    let badge = if entry.expandable() {
        let chevron = if entry.expanded {
            skin.g.chevron_down
        } else {
            skin.g.chevron_right
        };
        format!("{chevron} {}", entry.change_badge)
    } else {
        String::new()
    };
    let badge_w = width(&badge);
    // Line the badge up with the right edge every card's border sits on.
    let reserve = if badge_w > 0 { badge_w + 5 } else { 0 };

    let summary = tool_inline_summary(entry);
    let avail = block.width().saturating_sub(x + 2 + reserve);
    if avail > 0 && !summary.is_empty() {
        block.print(
            &[Span::styled(
                clip_codepoints(&summary, avail),
                st(v.body_fg, row_bg),
            )],
            x + 1,
            0,
        );
    }
    if badge_w > 0 {
        let fg = if entry.expanded { p.accent_purple } else { p.label };
        block.print_right(&[Span::styled(badge, st(fg, row_bg))], 0, badge_w + 4);
    }
}

/// The context chips a user entry was submitted with, wrapped exactly as
/// `measure_attachment_rows` counted them.
fn draw_timeline_attachment_chips(
    block: &mut Pane<'_>,
    skin: &Skin,
    entry: &TimelineEntry,
    body_x: u16,
    body_w: u16,
    body_top: u16,
    clip_top: u16,
) {
    let p = &skin.p;
    let mut row: u16 = 0;
    let mut x: u16 = 0;
    for a in &entry.attachments {
        let chip = format!(" {} ", a.label);
        let chip_w = width(&chip);
        let needed = if x == 0 { chip_w } else { chip_w + 1 };
        let chip_x = if x + needed > body_w && x > 0 {
            row += 1;
            x = chip_w;
            0
        } else {
            let at = if x == 0 { 0 } else { x + 1 };
            x += needed;
            at
        };
        let absolute = body_top + row;
        if absolute < clip_top {
            continue;
        }
        let draw_row = absolute - clip_top;
        if draw_row >= block.height() {
            break;
        }
        let is_image = a.kind == crate::state::LogAttachmentKind::Image;
        let bg = if is_image { p.accent_purple } else { p.warn };
        let fg = if is_image { p.text } else { p.bg };
        // Keep an overlong chip inside the card instead of painting its border.
        let avail = body_w.saturating_sub(chip_x);
        block.print(
            &[Span::styled(
                crate::ui::text::truncate_to_width(&chip, avail).to_string(),
                stb(fg, bg),
            )],
            body_x + chip_x,
            draw_row,
        );
    }
}

fn draw_clipped_card_border(
    card: &mut Pane<'_>,
    fg: ratatui::style::Color,
    bg: ratatui::style::Color,
    clip_top: u16,
    full_card_h: u16,
) {
    let w = card.width();
    if w < 2 {
        return;
    }
    let style = st(fg, bg);
    for r in 0..card.height() {
        card.write_cell(0, r, "│", style);
        card.write_cell(w - 1, r, "│", style);
    }
    if clip_top == 0 {
        card.write_cell(0, 0, "╭", style);
        card.write_cell(w - 1, 0, "╮", style);
        for x in 1..w - 1 {
            card.write_cell(x, 0, "─", style);
        }
    }
    // The bottom edge is only in view when the whole card fits.
    let bottom = full_card_h.saturating_sub(1).saturating_sub(clip_top);
    if bottom < card.height() {
        card.write_cell(0, bottom, "╰", style);
        card.write_cell(w - 1, bottom, "╯", style);
        for x in 1..w - 1 {
            card.write_cell(x, bottom, "─", style);
        }
    }
}

fn markdown_style(kind: MarkdownKind, v: &Visual, p: &Palette) -> Style {
    let base = st(v.body_fg, v.card_bg);
    match kind {
        MarkdownKind::Heading1 | MarkdownKind::Heading2 => {
            st(p.text, v.card_bg).add_modifier(Modifier::BOLD)
        }
        MarkdownKind::Heading3 => st(v.label_fg, v.card_bg).add_modifier(Modifier::BOLD),
        MarkdownKind::Quote => st(p.muted, p.quote_bg).add_modifier(Modifier::ITALIC),
        MarkdownKind::TableHeader => base.add_modifier(Modifier::BOLD),
        MarkdownKind::TableRule => st(p.border, v.card_bg),
        MarkdownKind::Code => st(p.text, p.code_bg),
        MarkdownKind::DiffHeader => st(p.text, p.code_bg).add_modifier(Modifier::BOLD),
        MarkdownKind::DiffHunk => st(p.accent_purple, p.code_bg).add_modifier(Modifier::BOLD),
        MarkdownKind::DiffContext => st(p.muted, p.code_bg),
        MarkdownKind::DiffRemoved => st(p.err, p.code_bg),
        MarkdownKind::DiffAdded => st(p.diff_add, p.code_bg),
        MarkdownKind::Rule => st(p.border, v.card_bg),
        _ => {
            if v.italic {
                base.add_modifier(Modifier::ITALIC)
            } else {
                base
            }
        }
    }
}

fn draw_markdown_line(
    pane: &mut Pane<'_>,
    skin: &Skin,
    line: &MarkdownLine,
    x: u16,
    row: u16,
    w: u16,
    v: &Visual,
) {
    let p = &skin.p;
    let style = markdown_style(line.kind, v, p);

    // Full-width background for the block kinds that have one.
    if matches!(
        line.kind,
        MarkdownKind::Code
            | MarkdownKind::Quote
            | MarkdownKind::DiffHeader
            | MarkdownKind::DiffHunk
            | MarkdownKind::DiffContext
            | MarkdownKind::DiffRemoved
            | MarkdownKind::DiffAdded
    ) {
        for cx in x..(x + w).min(pane.width()) {
            pane.write_cell(cx, row, " ", style);
        }
    }

    // Gutter glyph.
    let gutter = match line.kind {
        MarkdownKind::Code => Some(("▍", st(v.dot, p.code_bg))),
        MarkdownKind::DiffAdded => Some(("▏", st(p.diff_add, p.code_bg))),
        MarkdownKind::DiffRemoved => Some(("▏", st(p.err, p.code_bg))),
        MarkdownKind::DiffHunk => Some(("▏", st(p.accent_purple, p.code_bg))),
        MarkdownKind::DiffHeader | MarkdownKind::DiffContext => {
            Some(("▏", st(p.border, p.code_bg)))
        }
        MarkdownKind::Quote => Some(("▎", st(p.quote_border, p.quote_bg))),
        _ => None,
    };
    let text_x = match gutter {
        Some((glyph, gs)) => {
            pane.write_cell(x, row, glyph, gs);
            x + 2
        }
        None => x,
    };

    let spans = inline_spans(&line.text, style, p, v.italic || line.kind == MarkdownKind::Quote);
    pane.print(&spans, text_x, row);
}

/// Resolve inline `` `code` ``, `**bold**` and `*italic*` into styled spans.
fn inline_spans<'a>(
    text: &'a str,
    base: Style,
    p: &Palette,
    allow_italic: bool,
) -> Vec<Span<'a>> {
    let mut out = Vec::new();
    let mut rest = text;

    while !rest.is_empty() {
        if let Some(start) = rest.find('`') {
            if let Some(end_rel) = rest[start + 1..].find('`') {
                let end = start + 1 + end_rel;
                if start > 0 {
                    out.extend(emphasis_spans(&rest[..start], base, allow_italic));
                }
                out.push(Span::styled(
                    format!(" {} ", &rest[start + 1..end]),
                    st(p.text, p.inline_code_bg).add_modifier(Modifier::BOLD),
                ));
                rest = &rest[end + 1..];
                continue;
            }
        }
        out.extend(emphasis_spans(rest, base, allow_italic));
        break;
    }
    out
}

fn emphasis_spans<'a>(text: &'a str, base: Style, allow_italic: bool) -> Vec<Span<'a>> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(start) = rest.find("**") {
            if let Some(end_rel) = rest[start + 2..].find("**") {
                let end = start + 2 + end_rel;
                if start > 0 {
                    out.push(Span::styled(&rest[..start], base));
                }
                out.push(Span::styled(
                    &rest[start + 2..end],
                    base.add_modifier(Modifier::BOLD),
                ));
                rest = &rest[end + 2..];
                continue;
            }
        }
        if allow_italic {
            if let Some(start) = rest.find('*') {
                if let Some(end_rel) = rest[start + 1..].find('*') {
                    let end = start + 1 + end_rel;
                    if start > 0 {
                        out.push(Span::styled(&rest[..start], base));
                    }
                    out.push(Span::styled(
                        &rest[start + 1..end],
                        base.add_modifier(Modifier::ITALIC),
                    ));
                    rest = &rest[end + 1..];
                    continue;
                }
            }
        }
        out.push(Span::styled(rest, base));
        break;
    }
    out
}

fn draw_prompt(
    prompt: &mut Pane<'_>,
    skin: &Skin,
    state: &State,
    _l: &SessionLayout,
) -> CursorPos {
    fill_bg(prompt, skin.p.bg);
    let p = &skin.p;
    hline(prompt, 0, p.border, p.bg);

    let card_w = prompt.width().saturating_sub(8);
    let inner_w = card_w.saturating_sub(4);
    let actions_w = prompt_actions_width(inner_w, state);
    let input_w = inner_w.saturating_sub(2 + actions_w);
    let requested = super::composer::prompt_visual_line_count(&state.prompt, input_w.max(1));

    let m = prompt_layout_metrics(prompt.height(), state.wants_prompt_context(), requested)?;

    let accent = prompt_accent(state, p);
    let mut card = prompt.child(4, m.card_y, card_w, m.card_h);
    fill_bg(&mut card, p.surface);
    let border_fg = if state.mode == Mode::Insert {
        accent
    } else {
        p.border
    };
    crate::ui::widgets::rounded_border(&mut card, border_fg, p.surface);

    let mut inner = card.child(2, m.inner_y, card.width().saturating_sub(4), m.inner_h);

    if m.show_context_row {
        draw_context_row(&mut inner, skin, state, accent);
    }

    inner.print(
        &[Span::styled(
            format!("{} ", skin.g.chevron_right),
            stb(accent, p.surface),
        )],
        0,
        m.input_row,
    );

    if actions_w > 0 {
        let x = inner.width().saturating_sub(actions_w);
        let mode_style = match state.mode {
            Mode::Insert => stb(p.bg, p.text),
            Mode::Normal => st(p.text, p.surface_select),
        };
        let plan_style = match state.prompt_mode {
            PromptMode::Build => st(p.text, p.surface_select),
            PromptMode::Plan => st(p.bg, accent),
        };
        let run_style = stb(p.bg, if state.prompt_mode == PromptMode::Plan { accent } else { p.text });
        inner.print(
            &[
                Span::styled(mode_label(state), mode_style),
                Span::styled("  ", bg_only(p.surface)),
                Span::styled(prompt_mode_label(state), plan_style),
                Span::styled("  ", bg_only(p.surface)),
                Span::styled(" Run ↵ ", run_style),
            ],
            x,
            m.input_row,
        );
    }

    let mut input = inner.child(2, m.input_row, input_w.max(1), m.input_h);
    draw_prompt_input(&mut input, skin, state)
}

fn draw_context_row(inner: &mut Pane<'_>, skin: &Skin, state: &State, accent: ratatui::style::Color) {
    let p = &skin.p;
    if state.attachments.is_empty() {
        let hint: Vec<Span> = match state.prompt_mode {
            PromptMode::Build => vec![Span::styled(
                "Drop screenshots or paste image paths to attach",
                st(p.label, p.surface),
            )],
            PromptMode::Plan => vec![
                Span::styled("App plan context:", stb(accent, p.surface)),
                Span::styled("  @ session  ", st(p.dim, p.surface)),
                Span::styled("# file  ", st(p.dim, p.surface)),
                Span::styled("drop image", st(p.dim, p.surface)),
            ],
        };
        inner.print(&hint, 0, 0);
        return;
    }

    let mut x = 0u16;
    for a in &state.attachments {
        let label = a.display_label();
        let chip = format!(" {label} ");
        let chip_w = width(&chip);
        if x + chip_w >= inner.width() {
            break;
        }
        let is_image = matches!(a, super::Attachment::Image { .. });
        let bg = if is_image { p.accent_purple } else { accent };
        let fg = if is_image { p.text } else { p.bg };
        inner.print(&[Span::styled(chip, stb(fg, bg))], x, 0);
        x += chip_w + 1;
    }
}

fn draw_prompt_input(input: &mut Pane<'_>, skin: &Skin, state: &State) -> CursorPos {
    let p = &skin.p;
    if input.width() == 0 || input.height() == 0 {
        return None;
    }

    if state.prompt.is_empty() {
        if state.mode == Mode::Insert {
            return Some((input.area().x, input.area().y));
        }
        input.print(
            &[Span::styled("Press i to type…", st(p.label, p.surface))],
            0,
            0,
        );
        return None;
    }

    let w = input.width();
    let total_rows = super::composer::prompt_visual_line_count(&state.prompt, w);
    let (cur_row, cur_col) = super::composer::prompt_cursor_visual_position(&state.prompt, w);
    let scroll = if total_rows > input.height() {
        cur_row
            .saturating_sub(input.height() - 1)
            .min(total_rows - input.height())
    } else {
        0
    };

    // Paint the text, wrapping exactly as the measurement did.
    let style = st(p.text, p.surface);
    let (mut row, mut col) = (0u16, 0u16);
    for g in unicode_segmentation::UnicodeSegmentation::graphemes(state.prompt.as_str(), true) {
        if matches!(g, "\n" | "\r") {
            row += 1;
            col = 0;
            continue;
        }
        let gw = width(g);
        if gw == 0 {
            continue;
        }
        if col > 0 && col + gw > w {
            row += 1;
            col = 0;
        }
        if row >= scroll {
            let draw_row = row - scroll;
            if draw_row < input.height() {
                input.write_cell(col, draw_row, g, style);
            }
        }
        col += gw;
    }

    if state.mode == Mode::Insert && cur_row >= scroll {
        let draw_row = cur_row - scroll;
        if draw_row < input.height() {
            return Some((
                input.area().x + cur_col.min(w.saturating_sub(1)),
                input.area().y + draw_row,
            ));
        }
    }
    None
}

fn draw_inspector(ins: &mut Pane<'_>, skin: &Skin, session: &Session, busy: bool) {
    fill_bg(ins, skin.p.surface);
    let p = &skin.p;
    for r in 0..ins.height() {
        ins.write_cell(0, r, "│", st(p.border, p.surface));
    }
    if ins.height() < 6 {
        return;
    }

    ins.print(&[Span::styled("Context", stb(p.text, p.surface))], 3, 1);
    hline(ins, 3, p.border, p.surface);

    let recap = super::inspector::compute_task_recap(session, busy);
    let mut y = 5;
    ins.print(&[Span::styled("CURRENT TASK", stb(p.label, p.surface))], 3, y);
    y += 1;
    ins.print(
        &[Span::styled(
            clip_codepoints(&recap.title, ins.width().saturating_sub(6)),
            stb(p.text, p.surface),
        )],
        3,
        y,
    );
    y += 1;
    if !recap.detail.is_empty() && y < ins.height() {
        ins.print(
            &[Span::styled(
                clip_codepoints(&recap.detail, ins.width().saturating_sub(6)),
                st(p.dim, p.surface),
            )],
            3,
            y,
        );
        y += 1;
    }
    if y < ins.height() {
        let (label, color) = recap.status.display(p);
        ins.print(&[Span::styled(label, st(color, p.surface))], 3, y);
        y += 2;
    }

    if y >= ins.height() {
        return;
    }
    ins.print(&[Span::styled("STEPS", stb(p.label, p.surface))], 3, y);
    y += 1;
    let steps = super::inspector::compute_steps(session, busy);
    if steps.is_empty() {
        if y < ins.height() {
            ins.print(
                &[Span::styled(
                    "No explicit plan yet",
                    st(p.dim, p.surface).add_modifier(Modifier::ITALIC),
                )],
                3,
                y,
            );
        }
        return;
    }
    for step in steps.iter().take(6) {
        if y >= ins.height().saturating_sub(1) {
            break;
        }
        let (glyph, color) = match step.status {
            super::inspector::StepStatus::Done => (skin.g.check, p.diff_add),
            super::inspector::StepStatus::Running => (skin.g.dot_filled, p.live),
            super::inspector::StepStatus::Pending => (skin.g.dot_outline, p.muted),
        };
        ins.print(&[Span::styled(glyph, st(color, p.surface))], 3, y);
        let fg = if step.status == super::inspector::StepStatus::Pending {
            p.dim
        } else {
            p.text
        };
        ins.print(
            &[Span::styled(
                clip_codepoints(&step.text, ins.width().saturating_sub(9)),
                st(fg, p.surface),
            )],
            6,
            y,
        );
        y += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{LogEntry, SessionStatus};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    fn session_with(log: Vec<LogEntry>) -> Session {
        Session {
            id: "s1".into(),
            project_id: "~/code/sqlv".into(),
            title: "sqlv — SQLite viewer".into(),
            model: "opus-4.6".into(),
            backend: "claude".into(),
            branch: "main".into(),
            status: SessionStatus::Running,
            status_text: "editing".into(),
            progress: 0.4,
            started_at_ms: 0,
            updated_at_ms: 0,
            tokens: 12_480,
            backend_session_id: String::new(),
            log,
        }
    }

    fn render_lines(w: u16, h: u16, state: &mut State, session: &Session, busy: bool) -> Vec<String> {
        let cfg = crate::config::parse(crate::config::DEFAULT_YAML).unwrap();
        let skin = crate::theme::DEFAULT_SKIN;
        let sessions = vec![session.clone()];
        let projects = crate::state::derive_projects(&sessions);
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, w, h));
            render(
                &mut root, &cfg, &skin, state, session, &projects, &sessions, busy, 0,
            );
        }
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf.cell((x, y)).unwrap().symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn the_header_humanizes_the_token_count() {
        let session = session_with(vec![LogEntry::new(1, LogKind::User, "hello")]);
        let mut state = State::new();
        let out = render_lines(180, 48, &mut state, &session, false).join("\n");
        // 12_480 reads as "12k", the same way the dashboard card renders it.
        assert!(out.contains("tokens 12k"), "{out}");
        assert!(!out.contains("tokens 12480"));
    }

    fn write_tool_log() -> Vec<LogEntry> {
        vec![
            LogEntry::new(1, LogKind::User, "write it"),
            LogEntry::new(2, LogKind::Tool, "Write — Dockerfile")
                .with_meta("tool_use")
                .with_payload(r#"{"file_path":"Dockerfile","content":"FROM oven/bun:1\nWORKDIR /app"}"#),
        ]
    }

    #[test]
    fn a_collapsed_tool_row_advertises_what_expanding_would_show() {
        let session = session_with(write_tool_log());
        let mut state = State::new();
        let out = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(out.contains("Write - Dockerfile"), "{out}");
        assert!(out.contains("2 lines"), "the badge is drawn: {out}");
        assert!(
            !out.contains("FROM oven/bun"),
            "but the body stays collapsed: {out}"
        );
    }

    #[test]
    fn an_expanded_tool_row_draws_its_content_beneath_the_summary() {
        let session = session_with(write_tool_log());
        let mut state = State::new();
        state.expanded_tools = vec![1]; // the tool's log index
        let lines = render_lines(180, 48, &mut state, &session, false);
        let out = lines.join("\n");
        assert!(out.contains("FROM oven/bun:1"), "{out}");
        assert!(out.contains("WORKDIR /app"), "{out}");

        let summary = lines.iter().position(|l| l.contains("Write - Dockerfile"));
        let body = lines.iter().position(|l| l.contains("FROM oven/bun:1"));
        assert!(summary < body, "the body follows the summary row");
    }

    #[test]
    fn a_tool_row_with_no_payload_renders_exactly_as_before() {
        // Sessions reopened from disk have no payloads; they must be untouched.
        let bare = session_with(vec![
            LogEntry::new(1, LogKind::User, "run it"),
            LogEntry::new(2, LogKind::Tool, "Bash — cargo test").with_meta("tool_use"),
        ]);
        let mut state = State::new();
        let lines = render_lines(180, 48, &mut state, &bare, false);
        let row = lines
            .iter()
            .find(|l| l.contains("Bash - cargo test"))
            .expect("the tool row is drawn");
        // The badge reserves nothing, so no chevron and no count appear.
        assert!(!row.contains('›'), "{row:?}");
        assert!(!row.contains('▾'), "{row:?}");
        assert!(!row.contains("lines"), "{row:?}");
    }

    #[test]
    fn the_project_list_is_always_drawn() {
        // The sidebar is permanent — there is no longer any state that can
        // take it away, at any width. Below the 84-column breakpoint it
        // narrows rather than disappearing.
        let session = session_with(vec![LogEntry::new(1, LogKind::User, "hello")]);
        for (w, h) in [(180u16, 48u16), (70, 30)] {
            let mut state = State::new();
            let out = render_lines(w, h, &mut state, &session, false).join("\n");
            assert!(out.contains("Projects"), "at {w}x{h}: {out}");
        }

        let mut state = State::new();
        let wide = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(wide.contains("~/code/sqlv"), "with room, paths too");
    }

    #[test]
    fn renders_the_screen_landmarks() {
        let session = session_with(vec![
            LogEntry::new(1, LogKind::User, "explain the layout"),
            LogEntry::new(2, LogKind::Agent, "It has three screens."),
        ]);
        let mut state = State::new();
        let all = render_lines(180, 48, &mut state, &session, false).join("\n");

        assert!(all.contains("atelier"));
        assert!(all.contains("~/code/sqlv"), "topbar shows the project");
        assert!(all.contains("SESSION"));
        assert!(all.contains("sqlv — SQLite viewer"));
        assert!(all.contains("Activity"));
        assert!(all.contains("Projects"), "sidebar header");
        assert!(all.contains("Context"), "inspector header");
        assert!(all.contains("YOU"));
        assert!(all.contains("explain the layout"));
        assert!(all.contains("It has three screens."));
        assert!(all.contains("BUILD"));
    }

    #[test]
    fn rendering_records_the_timeline_hit_map() {
        let session = session_with(vec![
            LogEntry::new(1, LogKind::User, "explain the layout"),
            LogEntry::new(2, LogKind::Agent, "It has three screens."),
        ]);
        let mut state = State::new();
        render_lines(180, 48, &mut state, &session, false);
        let hit = state.timeline_hits.expect("a full frame records geometry");
        assert!(hit.body.width > 0 && hit.body.height > 0);
        assert!(hit.body.x + hit.body.width <= 180);
        assert!(hit.body.y + hit.body.height <= 48);
        assert!(hit.content_w >= 10);

        // Too small for a timeline — the stale map must not survive.
        render_lines(20, 5, &mut state, &session, false);
        assert!(state.timeline_hits.is_none());
    }

    #[test]
    fn the_busy_loader_appears_only_while_a_turn_runs() {
        let session = session_with(vec![LogEntry::new(1, LogKind::User, "go")]);
        let mut state = State::new();
        let busy = render_lines(180, 48, &mut state, &session, true).join("\n");
        assert!(busy.contains("working"));

        let idle = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(!idle.contains("working"));
    }

    #[test]
    fn a_failed_turn_stops_the_loader() {
        // The full path the stuck-spinner bug travelled: session_busy over the
        // log decides `busy`, and `busy` decides whether the loader draws.
        use crate::ui::session::timeline::session_busy;

        // New format: error line + terminal Complete entry.
        let terminal = session_with(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Agent, "claude exited with code 1\nInvalid API key")
                .with_meta("error"),
            LogEntry::new(3, LogKind::Complete, "Turn failed.").with_meta("error"),
        ]);
        // Legacy format: the log just stops at the error line.
        let legacy = session_with(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Agent, "claude exited with code 1").with_meta("error"),
        ]);

        for (name, session) in [("terminal", terminal), ("legacy", legacy)] {
            let busy = session_busy(&session.log);
            assert!(!busy, "{name}: a failed turn must not read as busy");
            let mut state = State::new();
            let all = render_lines(180, 48, &mut state, &session, busy).join("\n");
            assert!(!all.contains("working"), "{name}: loader still animating");
            // The error itself stays visible in the transcript.
            assert!(all.contains("claude exited with code 1"), "{name}");
            // The synthetic terminal entry does not clutter the timeline.
            assert!(!all.contains("Turn failed."), "{name}");
        }
    }

    #[test]
    fn plan_mode_swaps_the_pill_and_context_hint() {
        let session = session_with(vec![]);
        let mut state = State::new();
        state.prompt_mode = PromptMode::Plan;
        let all = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(all.contains("PLAN"));
        assert!(all.contains("App plan context:"));
        assert!(all.contains("@ session"));
    }

    #[test]
    fn the_model_picker_lists_the_backend_models() {
        let session = session_with(vec![]);
        let mut state = State::new();
        state.model_options = super::super::builtin_model_options("claude");
        state.open_overlay(OverlayKind::ModelPicker);
        let all = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(all.contains("Claude default"));
        assert!(all.contains("Claude Fable 5"));
        assert!(all.contains("Claude Opus 5"));
        assert!(all.contains("Claude Sonnet 5"));
        assert!(all.contains("Claude Haiku 4.5"));
        assert!(all.contains("Type to filter models…"));

        // Filtering narrows the rows; a query typo leaves an empty-state row.
        state.overlay.as_mut().unwrap().query.insert_at_cursor("ha");
        let all = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(all.contains("Claude Haiku"));
        assert!(!all.contains("Claude Opus"));

        // A query matching nothing blames the query, not the backend: with a
        // catalog of hundreds, filtering to nothing is a typo, not an agent
        // that has no models.
        state.overlay.as_mut().unwrap().query.clear();
        state.overlay.as_mut().unwrap().query.insert_at_cursor("gpt");
        let all = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(all.contains("No claude models matching 'gpt'"), "{all}");

        let mut other = session_with(vec![]);
        other.backend = "mock".into();
        state.model_options.clear();
        state.overlay.as_mut().unwrap().query.clear();
        let all = render_lines(180, 48, &mut state, &other, false).join("\n");
        assert!(all.contains("No models for backend 'mock'"));
    }

    #[test]
    fn the_model_picker_renders_a_catalog_of_hundreds() {
        // opencode lists ~200 models; the popup windows them rather than
        // overflowing, and the loading placeholder carries no id to print.
        let session = session_with(vec![]);
        let mut state = State::new();
        state.model_options = (0..200)
            .map(|i| super::super::ModelOption {
                id: format!("provider/model-{i}"),
                label: format!("model-{i}"),
                description: "provider".into(),
            })
            .collect();
        state.model_options.insert(
            0,
            super::super::ModelOption {
                id: String::new(),
                label: "Loading models…".into(),
                description: "asking opencode".into(),
            },
        );
        state.open_overlay(OverlayKind::ModelPicker);
        for (w, h) in [(180u16, 48u16), (120, 40), (60, 12)] {
            let all = render_lines(w, h, &mut state, &session, false).join("\n");
            assert!(!all.is_empty());
        }
        let all = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(all.contains("Loading models…"));
    }

    #[test]
    fn the_model_picker_clamps_a_stale_selection() {
        let session = session_with(vec![]);
        let mut state = State::new();
        state.model_options = super::super::builtin_model_options("claude");
        state.open_overlay(OverlayKind::ModelPicker);
        state.overlay.as_mut().unwrap().selected = 99;
        render_lines(180, 48, &mut state, &session, false);
        assert_eq!(state.overlay.as_ref().unwrap().selected, 4);
    }

    #[test]
    fn attachments_render_as_chips() {
        let session = session_with(vec![]);
        let mut state = State::new();
        state.append_attachment(super::super::Attachment::Image {
            absolute_path: "/tmp/shot.png".into(),
            label: "shot.png".into(),
            format: super::super::ImageFormat::Png,
            width: 1,
            height: 1,
            size_bytes: 1,
        });
        let all = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(all.contains("shot.png"));
    }

    #[test]
    fn timeline_user_entries_show_their_attachment_chips() {
        use crate::state::{LogAttachment, LogAttachmentKind};
        let session = session_with(vec![LogEntry::new(1, LogKind::User, "explain this file")
            .with_attachments(vec![LogAttachment {
                kind: LogAttachmentKind::File,
                label: "src/lib.rs".into(),
            }])]);
        let mut state = State::new();
        let lines = render_lines(180, 48, &mut state, &session, false);

        // The prompt text also appears in the sidebar and inspector, so anchor
        // the search to the timeline entry's label row.
        let entry_row = lines
            .iter()
            .position(|l| l.contains("YOU"))
            .expect("the user entry renders");
        let chip_row = lines[entry_row..]
            .iter()
            .position(|l| l.contains("src/lib.rs"))
            .expect("the linked file renders as a chip");
        let text_row = lines[entry_row..]
            .iter()
            .position(|l| l.contains("explain this file"))
            .expect("the message body still renders");
        assert!(
            chip_row < text_row,
            "chips sit above the message text ({chip_row} vs {text_row})"
        );
    }

    #[test]
    fn normal_mode_shows_the_composer_placeholder() {
        let session = session_with(vec![]);
        let mut state = State::new();
        state.mode = Mode::Normal;
        let all = render_lines(180, 48, &mut state, &session, false).join("\n");
        assert!(all.contains("Press i to type…"));
        assert!(all.contains("NORMAL"));
    }

    #[test]
    fn tool_entries_collapse_to_a_single_summary_row() {
        let session = session_with(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Tool, "read — src/main.rs").with_meta("tool_execution_start"),
        ]);
        let mut state = State::new();
        let lines = render_lines(180, 48, &mut state, &session, false);

        // Exactly one timeline row, carrying both the label and the summary.
        let rows: Vec<&String> = lines.iter().filter(|l| l.contains("TOOL")).collect();
        assert_eq!(rows.len(), 1, "the tool call occupies exactly one row");
        assert!(rows[0].contains("read - src/main.rs"), "{:?}", rows[0]);

        // It also shows up in the inspector's derived step list, which is a
        // different panel — so the raw path legitimately appears twice.
        assert_eq!(
            lines.iter().filter(|l| l.contains("src/main.rs")).count(),
            2
        );
    }

    #[test]
    fn renders_at_pathological_sizes_without_overflowing() {
        let session = session_with(vec![
            LogEntry::new(1, LogKind::User, "a fairly long user message to wrap"),
            LogEntry::new(2, LogKind::Agent, "## Heading\n- bullet\n\n```\ncode\n```"),
            LogEntry::new(3, LogKind::Tool, "read — x").with_meta("tool_execution_start"),
            LogEntry::new(4, LogKind::Tool, "Write — big.rs")
                .with_meta("tool_use")
                .with_payload(r#"{"file_path":"big.rs","content":"one\ntwo\nthree\nfour"}"#),
        ]);
        for w in [0u16, 1, 2, 3, 4, 8, 16, 30, 60, 84, 100, 116, 150, 240] {
            for h in [0u16, 1, 2, 3, 4, 8, 12, 16, 20, 24, 48] {
                for busy in [true, false] {
                    let mut state = State::new();
                    state.prompt.insert_at_cursor("a multi\nline\ndraft");
                    let _ = render_lines(w, h, &mut state, &session, busy);

                    // The expanded body and the selection highlight must survive
                    // every clipping edge too.
                    let mut state = State::new();
                    state.expanded_tools = vec![3];
                    state.mode = Mode::Normal;
                    state.focus = Focus::Timeline;
                    state.timeline_selected = Some(3);
                    state.timeline_reveal = true;
                    let _ = render_lines(w, h, &mut state, &session, busy);

                    let mut state = State::new();
                    state.model_options = super::super::builtin_model_options("claude");
                    state.open_overlay(OverlayKind::ModelPicker);
                    let _ = render_lines(w, h, &mut state, &session, busy);
                }
            }
        }
    }

    #[test]
    fn the_cursor_lands_in_the_composer_while_typing() {
        let session = session_with(vec![]);
        let mut state = State::new();
        state.prompt.insert_at_cursor("hello");

        let cfg = crate::config::parse(crate::config::DEFAULT_YAML).unwrap();
        let skin = crate::theme::DEFAULT_SKIN;
        let sessions = vec![session.clone()];
        let projects = crate::state::derive_projects(&sessions);
        let mut buf = Buffer::empty(Rect::new(0, 0, 180, 48));
        let mut root = Pane::new(&mut buf, Rect::new(0, 0, 180, 48));
        let cursor = render(
            &mut root, &cfg, &skin, &mut state, &session, &projects, &sessions, false, 0,
        );
        let (cx, cy) = cursor.expect("insert mode places a cursor");
        assert!(cx > 0 && cy > 0);
        assert!(cx < 180 && cy < 48);
    }
}

#[cfg(test)]
mod visual {
    use super::tests_support::*;
    #[test]
    #[ignore]
    fn print_frame() {
        for l in demo_frame(150, 40) {
            println!("|{l}|");
        }
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;
    use crate::state::{LogEntry, SessionStatus};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    pub fn demo_frame(w: u16, h: u16) -> Vec<String> {
        let session = Session {
            id: "s1".into(),
            project_id: "~/code/sqlv".into(),
            title: "sqlv — SQLite viewer".into(),
            model: "opus-4.6".into(),
            backend: "claude".into(),
            branch: "opus/sqlv-rework".into(),
            status: SessionStatus::Running,
            status_text: "editing".into(),
            progress: 0.6,
            started_at_ms: 0,
            updated_at_ms: 0,
            tokens: 12480,
            backend_session_id: String::new(),
            log: vec![
                LogEntry::new(68_160_000, LogKind::User, "Add a --json flag to the viewer"),
                LogEntry::new(68_161_000, LogKind::Tool, "read — src/main.rs")
                    .with_meta("tool_execution_start"),
                LogEntry::new(
                    68_162_000,
                    LogKind::Agent,
                    "## Plan\n- parse the flag\n- thread it through `render`\n\nStarting now.",
                ),
            ],
        };
        let cfg = crate::config::parse(crate::config::DEFAULT_YAML).unwrap();
        let skin = crate::theme::DEFAULT_SKIN;
        let sessions = vec![session.clone()];
        let projects = crate::state::derive_projects(&sessions);
        let mut state = State::new();
        state.prompt.insert_at_cursor("also add tests");
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, w, h));
            render(&mut root, &cfg, &skin, &mut state, &session, &projects, &sessions, true, 1);
        }
        (0..h)
            .map(|y| (0..w).map(|x| buf.cell((x, y)).unwrap().symbol().to_string()).collect())
            .collect()
    }
}
