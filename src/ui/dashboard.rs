//! The dashboard screen. Ports `screens/dashboard.zig`.
//!
//! Layout is a stack of fixed-height bands whose sizes come from terminal
//! breakpoints (see [`compute_body_layout`]); the constants are transcribed
//! verbatim from the Zig source.

use ratatui::text::Span;

use crate::config::{Action, Config, Scope};
use crate::state::{Project, ProjectStatus, Session, SessionStatus};
use crate::theme::Skin;
use crate::ui::pane::Pane;
use crate::ui::text::{clip_codepoints, width, width_of_all};
use crate::ui::widgets::{fill_bg, hline, rounded_border};
use crate::ui::{bg_only, st, stb};

/// Everything the dashboard renders, derived once per frame.
pub struct DashboardData<'a> {
    pub greeting: &'static str,
    pub user_display: &'a str,
    pub user_initials: &'a str,
    pub active_agents: u32,
    pub sessions_today: u32,
    pub sessions_today_delta: i32,
    pub tokens_total: u64,
    pub avg_cost_text: &'static str,
    pub projects: &'a [Project],
    pub sessions: &'a [Session],
    pub connection_host: &'static str,
    pub spend_today_text: &'static str,
    pub uptime_text: &'static str,
}

/// Placeholder values the Zig build hardcoded. Left as-is: wiring them to real
/// data sources is a feature, not part of the port.
const AVG_COST_TEXT: &str = "8m";
const CONNECTION_HOST: &str = "anthropic.com";
const SPEND_TODAY_TEXT: &str = "$2.40 today";
const UPTIME_TEXT: &str = "uptime 4d 12h";

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

pub fn compute<'a>(
    projects: &'a [Project],
    sessions: &'a [Session],
    user_display: &'a str,
    user_initials: &'a str,
    now_ms: i64,
) -> DashboardData<'a> {
    let mut active_agents = 0;
    let mut sessions_today = 0;
    let mut tokens_total: u64 = 0;
    for s in sessions {
        if s.status == SessionStatus::Running {
            active_agents += 1;
        }
        if now_ms - s.started_at_ms < DAY_MS {
            sessions_today += 1;
        }
        tokens_total = tokens_total.saturating_add(s.tokens);
    }

    DashboardData {
        greeting: greeting_for(now_ms / 1000),
        user_display,
        user_initials,
        active_agents,
        sessions_today,
        sessions_today_delta: sessions_today.min(3) as i32,
        tokens_total,
        avg_cost_text: AVG_COST_TEXT,
        projects,
        sessions,
        connection_host: CONNECTION_HOST,
        spend_today_text: SPEND_TODAY_TEXT,
        uptime_text: UPTIME_TEXT,
    }
}

/// Time-of-day greeting. Note this is UTC — the Zig version did no timezone
/// conversion and neither does this.
pub fn greeting_for(epoch_s: i64) -> &'static str {
    let tod = epoch_s.rem_euclid(86_400);
    let hour = tod / 3600;
    match hour {
        h if h < 5 => "night",
        h if h < 12 => "morning",
        h if h < 18 => "afternoon",
        _ => "evening",
    }
}

/// Avatar initials: first letter of each word, max 4; falls back to the first
/// two characters for a single word.
pub fn initials_of(name: &str) -> String {
    if name.is_empty() {
        return "?".to_string();
    }
    let mut out = String::new();
    let mut count = 0;
    let mut take_next = true;
    for ch in name.chars() {
        if matches!(ch, ' ' | '-' | '_') {
            take_next = true;
            continue;
        }
        if take_next && count < 4 {
            out.extend(ch.to_uppercase());
            count += 1;
            take_next = false;
        }
    }
    if count < 2 && name.chars().count() >= 2 {
        return name.chars().take(2).flat_map(|c| c.to_uppercase()).collect();
    }
    out
}

pub fn count_running(sessions: &[Session]) -> u32 {
    sessions
        .iter()
        .filter(|s| s.status == SessionStatus::Running)
        .count() as u32
}

/// Distinct projects among *running* sessions.
pub fn count_active_projects(sessions: &[Session]) -> u32 {
    let mut seen: Vec<&str> = Vec::new();
    for s in sessions {
        if s.status != SessionStatus::Running {
            continue;
        }
        if !seen.contains(&s.project_id.as_str()) {
            seen.push(&s.project_id);
        }
    }
    seen.len() as u32
}

pub fn plural_s(n: u32) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

pub fn tokens_format(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}k", n / 1000)
    } else {
        n.to_string()
    }
}

/// Split `"$2.40 today"` at the first space.
pub fn split_spend_text(text: &str) -> (&str, &str) {
    match text.find(' ') {
        Some(i) => (&text[..i], &text[i + 1..]),
        None => (text, ""),
    }
}

/// Elapsed time since a session started, e.g. `"12m"` or `"2h09"`.
pub fn runtime_label(started_at_ms: i64, now_ms: i64) -> String {
    let ms = (now_ms - started_at_ms).max(0);
    if ms < 3_600_000 {
        return format!("{}m", ms / 60_000);
    }
    let h = ms / 3_600_000;
    let mins = (ms % 3_600_000) / 60_000;
    if mins < 10 {
        format!("{h}h0{mins}")
    } else {
        format!("{h}h{mins}")
    }
}

/// `"touched 5m ago"`. Sub-minute deltas floor to 1 minute, never "0m".
pub fn relative_touched_label(touched_at_ms: i64, now_ms: i64) -> String {
    let delta = (now_ms - touched_at_ms).max(0);
    if delta < 3_600_000 {
        format!("touched {}m ago", (delta / 60_000).max(1))
    } else if delta < DAY_MS {
        format!("touched {}h ago", delta / 3_600_000)
    } else {
        format!("touched {}d ago", delta / DAY_MS)
    }
}

// ─── Layout ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyLayout {
    pub inner_x: u16,
    pub inner_w: u16,
    pub hero_y: u16,
    pub hero_h: u16,
    pub stats_y: u16,
    pub stats_h: u16,
    pub active_y: u16,
    pub active_h: u16,
    pub lower_y: u16,
    pub lower_h: u16,
    pub stat_w: u16,
}

pub fn compute_body_layout(width: u16, height: u16) -> BodyLayout {
    let pad_x: u16 = if width >= 120 { 5 } else { 3 };
    let inner_x = if width > pad_x { pad_x } else { 0 };
    let inner_w = if width > pad_x * 2 {
        width - pad_x * 2
    } else {
        width
    };

    let top_pad: u16 = if height >= 32 { 3 } else { 1 };
    let gap: u16 = if height >= 36 { 2 } else { 1 };
    let hero_h: u16 = if height >= 34 { 6 } else { 5 };
    let stats_h: u16 = if height >= 30 { 7 } else { 5 };
    let min_active_h: u16 = if height >= 32 { 9 } else { 7 };
    let desired_active_h: u16 = if height >= 42 {
        14
    } else if height >= 34 {
        12
    } else {
        min_active_h
    };
    let reserved_before_active = top_pad + hero_h + gap + stats_h + gap;
    let min_lower_h: u16 = if height >= 34 { 9 } else { 6 };

    let active_h = if height <= reserved_before_active + min_lower_h {
        min_active_h
    } else {
        desired_active_h.min(min_active_h.max(height - reserved_before_active - min_lower_h))
    };

    let stats_y = top_pad + hero_h + gap;
    let active_y = stats_y + stats_h + gap;
    let lower_y = active_y + active_h + gap;
    let lower_h = height.saturating_sub(lower_y);
    let stat_w = if inner_w >= 4 * 18 + 3 * 2 {
        (inner_w - 6) / 4
    } else {
        inner_w / 4
    };

    BodyLayout {
        inner_x,
        inner_w,
        hero_y: top_pad,
        hero_h,
        stats_y,
        stats_h: if height > stats_y {
            stats_h.min(height - stats_y)
        } else {
            0
        },
        active_y,
        active_h: if height > active_y {
            active_h.min(height - active_y)
        } else {
            0
        },
        lower_y,
        lower_h,
        stat_w,
    }
}

// ─── Render ───────────────────────────────────────────────────────────────

pub fn render(
    root: &mut Pane<'_>,
    cfg: &Config,
    skin: &Skin,
    data: &DashboardData<'_>,
    selected_idx: u32,
    now_ms: i64,
) {
    fill_bg(root, skin.p.bg);

    let top_h: u16 = if root.height() >= 16 { 3 } else { 2 };
    let foot_h: u16 = if root.height() >= 18 { 2 } else { 1 };

    {
        let mut bar = root.child(0, 0, root.width(), top_h);
        draw_topbar(&mut bar, skin, data);
    }

    let foot_y = if root.height() > foot_h {
        root.height() - foot_h
    } else {
        0
    };
    {
        let mut foot = root.child(0, foot_y, root.width(), foot_h);
        draw_footer(&mut foot, cfg, skin, data);
    }

    // Drawn after the footer so the body wins in degenerate sizes, matching
    // the Zig draw order.
    let reserved = top_h + foot_h;
    let body_h = root.height().saturating_sub(reserved);
    let mut body = root.child(0, top_h, root.width(), body_h);
    draw_body(&mut body, skin, data, selected_idx, now_ms);
}

fn draw_topbar(bar: &mut Pane<'_>, skin: &Skin, data: &DashboardData<'_>) {
    fill_bg(bar, skin.p.bg);
    if bar.height() == 0 {
        return;
    }
    let p = &skin.p;
    let row = if bar.height() > 1 { 1 } else { 0 };
    let dot = format!("{} ", skin.g.dot_filled);

    let left = [
        Span::styled(dot.clone(), st(p.text, p.bg)),
        Span::styled("atelier", stb(p.text, p.bg)),
        Span::styled(" / agents", st(p.label, p.bg)),
        Span::styled("   │   ", st(p.border, p.bg)),
        Span::styled("Workspace", st(p.muted, p.bg)),
        Span::styled(" / ", st(p.inactive, p.bg)),
        Span::styled("All projects", stb(p.text, p.bg)),
    ];
    bar.print(&left, 3, row);

    let (amount, label) = split_spend_text(data.spend_today_text);
    let active_text = format!("{} active", data.active_agents);
    let right = [
        Span::styled(" ", bg_only(p.surface)),
        Span::styled(dot, st(p.live, p.surface)),
        Span::styled(active_text, stb(p.text, p.surface)),
        Span::styled("  ", bg_only(p.bg)),
        Span::styled(amount, stb(p.text, p.surface)),
        Span::styled(" ", bg_only(p.surface)),
        Span::styled(label, st(p.muted, p.surface)),
        Span::styled("  ", bg_only(p.bg)),
        Span::styled(data.uptime_text, st(p.muted, p.surface)),
        Span::styled("  ", bg_only(p.bg)),
        Span::styled(" ", bg_only(p.text)),
        Span::styled(data.user_initials, stb(p.bg, p.text)),
        Span::styled(" ", bg_only(p.text)),
    ];
    // The Zig version summed byte lengths here, which pushed the cluster two
    // columns left of the intended 3-column margin because of the `● ` glyph.
    let right_w = width_of_all(right.iter().map(|s| s.content.as_ref()));
    bar.print_right(&right, row, right_w + 3);

    hline(bar, bar.height() - 1, p.border, p.bg);
}

fn draw_footer(foot: &mut Pane<'_>, cfg: &Config, skin: &Skin, data: &DashboardData<'_>) {
    fill_bg(foot, skin.p.bg);
    if foot.height() == 0 {
        return;
    }
    let p = &skin.p;
    hline(foot, 0, p.border, p.bg);

    let ns = cfg
        .first_display_scoped(Scope::Dashboard, Action::NewSession)
        .unwrap_or("n");
    let cp = cfg
        .first_display_scoped(Scope::Dashboard, Action::CommandPalette)
        .unwrap_or("/");
    let stg = cfg
        .first_display_scoped(Scope::Dashboard, Action::OpenSettings)
        .unwrap_or("s");
    // Help is deliberately global-only.
    let help = crate::config::keymap::first_display(&cfg.global, Action::Help).unwrap_or("?");

    let row = if foot.height() > 1 { 1 } else { 0 };
    let mut x = draw_key_hint(foot, row, 3, skin, ns, "new session");
    x = draw_key_hint(foot, row, x + 2, skin, cp, "command palette");
    x = draw_key_hint(foot, row, x + 2, skin, stg, "settings");
    draw_key_hint(foot, row, x + 2, skin, help, "help");

    let dot = format!("{} ", skin.g.dot_filled);
    let right = [
        Span::styled(dot, st(p.live, p.bg)),
        Span::styled("connected  ", stb(p.text, p.bg)),
        Span::styled(data.connection_host, st(p.label, p.bg)),
    ];
    let right_w = width_of_all(right.iter().map(|s| s.content.as_ref()));
    foot.print_right(&right, row, right_w + 3);
}

/// A padded key chip followed by its label. Returns the next free column.
fn draw_key_hint(
    win: &mut Pane<'_>,
    row: u16,
    x: u16,
    skin: &Skin,
    keytext: &str,
    label: &str,
) -> u16 {
    if x >= win.width() {
        return x;
    }
    let p = &skin.p;
    let spans = [
        Span::styled(" ", bg_only(p.surface_select)),
        Span::styled(keytext, stb(p.text, p.surface_select)),
        Span::styled(" ", bg_only(p.surface_select)),
        Span::styled(" ", bg_only(p.bg)),
        Span::styled(label, st(p.muted, p.bg)),
    ];
    win.print(&spans, x, row);
    x + width(keytext) + width(label) + 4
}

fn draw_body(
    body: &mut Pane<'_>,
    skin: &Skin,
    data: &DashboardData<'_>,
    selected_idx: u32,
    now_ms: i64,
) {
    fill_bg(body, skin.p.bg);
    let l = compute_body_layout(body.width(), body.height());
    if l.inner_w == 0 || body.height() == 0 {
        return;
    }
    let p = &skin.p;

    body.print(
        &[Span::styled("OVERVIEW", stb(p.label, p.bg))],
        l.inner_x,
        l.hero_y,
    );
    let hero = format!("Good {}, {}", data.greeting, data.user_display);
    body.print(&[Span::styled(hero, stb(p.text, p.bg))], l.inner_x, l.hero_y + 2);

    let running = count_running(data.sessions);
    let nprojects = count_active_projects(data.sessions);
    let sub = format!(
        "You have {running} agent{} running across {nprojects} project{}.",
        plural_s(running),
        plural_s(nprojects)
    );
    body.print(&[Span::styled(sub, st(p.muted, p.bg))], l.inner_x, l.hero_y + 4);

    if l.stats_h > 0 {
        draw_stat_cards(body, skin, data, l.inner_x, l.stats_y, l.stat_w, l.stats_h);
    }
    if l.active_h > 0 {
        draw_active_sessions(
            body,
            skin,
            data,
            l.inner_x,
            l.active_y,
            l.inner_w,
            l.active_h,
            selected_idx,
            now_ms,
        );
    }
    if l.lower_h > 0 {
        draw_lower_row(
            body, skin, data, l.inner_x, l.lower_y, l.inner_w, l.lower_h, now_ms,
        );
    }
}

fn draw_stat_cards(
    body: &mut Pane<'_>,
    skin: &Skin,
    data: &DashboardData<'_>,
    x: u16,
    y: u16,
    card_w: u16,
    card_h: u16,
) {
    let tokens = tokens_format(data.tokens_total);
    let cards: [(&str, String, Option<i32>); 4] = [
        ("Active agents", data.active_agents.to_string(), None),
        (
            "Sessions today",
            data.sessions_today.to_string(),
            Some(data.sessions_today_delta),
        ),
        ("Tokens", tokens, None),
        ("Avg task", data.avg_cost_text.to_string(), Some(-12)),
    ];
    for (i, (label, value, delta)) in cards.iter().enumerate() {
        let cx = x + (i as u16) * (card_w + 2);
        draw_stat_card(body, skin, cx, y, card_w, card_h, label, value, *delta);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_stat_card(
    body: &mut Pane<'_>,
    skin: &Skin,
    x: u16,
    y: u16,
    w: u16,
    h_in: u16,
    label: &str,
    value: &str,
    delta: Option<i32>,
) {
    let max_h: u16 = if body.height() >= y + 7 { 7 } else { 5 };
    let h = h_in.min(max_h);
    if x + w > body.width() || y + h > body.height() {
        return;
    }
    let p = &skin.p;
    let mut card = body.child(x, y, w, h);
    fill_bg(&mut card, p.surface);
    rounded_border(&mut card, p.border, p.surface);

    card.print(&[Span::styled(label, st(p.dim, p.surface))], 2, 1);

    if let Some(d) = delta {
        let text = if d >= 0 {
            format!("+{d}")
        } else {
            d.to_string()
        };
        let tw = width(&text);
        if card.width() > tw + 2 {
            let color = if d >= 0 { p.diff_add } else { p.warn };
            let col = card.width() - 2 - tw;
            card.print(&[Span::styled(text, stb(color, p.surface))], col, 1);
        }
    }

    card.print(&[Span::styled(value, stb(p.text, p.surface))], 2, 2);

    if card.height() >= 6 && card.width() >= 14 {
        let sw = card.width().saturating_sub(4);
        let base_y = card.height() - 2;
        draw_sparkline(&mut card, skin, 2, base_y, sw);
    }
}

/// A fixed decorative sparkline; bars grow upward from `y`, two columns apart.
fn draw_sparkline(card: &mut Pane<'_>, skin: &Skin, x: u16, y: u16, w: u16) {
    const BARS: [u16; 9] = [1, 1, 2, 1, 2, 2, 3, 2, 3];
    let p = &skin.p;
    let max_bars = 9u16.min(w / 2);
    for i in 0..max_bars {
        let color = if i + 2 >= max_bars {
            p.text
        } else if i + 4 >= max_bars {
            p.muted
        } else {
            p.label
        };
        let bar_h = BARS[i as usize];
        let mut j = 0;
        while j < bar_h && y >= j && y - j > 2 {
            card.write_cell(x + i * 2, y - j, "│", st(color, p.surface));
            j += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_active_sessions(
    body: &mut Pane<'_>,
    skin: &Skin,
    data: &DashboardData<'_>,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    selected_idx: u32,
    now_ms: i64,
) {
    if h < 4 || y >= body.height() {
        return;
    }
    let p = &skin.p;

    let running: Vec<&Session> = data
        .sessions
        .iter()
        .filter(|s| s.status == SessionStatus::Running)
        .collect();

    let header = [
        Span::styled("Active sessions", stb(p.text, p.bg)),
        Span::styled("  ", bg_only(p.bg)),
        Span::styled(running.len().to_string(), st(p.label, p.bg)),
    ];
    body.print(&header, x, y);

    let view_all = format!("View all {} ", skin.g.arrow_right);
    let vw = width(&view_all);
    let vx = if w > vw { x + w - vw } else { x };
    body.print(&[Span::styled(view_all, st(p.muted, p.bg))], vx, y);

    if running.is_empty() {
        return;
    }

    let card_y = y + 2;
    let max_card_h = body.height().saturating_sub(card_y);
    let list_h = (h - 2).min(max_card_h);
    if list_h < 4 {
        return;
    }

    let mut card = body.child(x, card_y, w, list_h);
    fill_bg(&mut card, p.surface);
    rounded_border(&mut card, p.border, p.surface);

    // Each row is two lines tall.
    let visible_cap = if list_h > 3 { (list_h - 2) / 2 } else { 0 } as usize;
    if visible_cap == 0 {
        return;
    }
    let selected = (selected_idx as usize).min(running.len() - 1);
    // Bottom-anchored viewport.
    let start_idx = if selected >= visible_cap {
        selected + 1 - visible_cap
    } else {
        0
    };

    let mut row: u16 = 1;
    let mut idx = start_idx;
    while idx < running.len() && idx < start_idx + visible_cap {
        if row + 1 >= list_h {
            break;
        }
        draw_session_row(&mut card, skin, row, running[idx], idx == selected, now_ms);
        row += 2;
        idx += 1;
    }
}

fn draw_session_row(
    card: &mut Pane<'_>,
    skin: &Skin,
    row: u16,
    s: &Session,
    selected: bool,
    now_ms: i64,
) {
    let p = &skin.p;
    let dot_color = if s.status == SessionStatus::Running {
        p.live
    } else {
        p.warn
    };
    let bg = if selected { p.surface_select } else { p.surface };

    if selected {
        fill_row_interior(card, row, bg);
        fill_row_interior(card, row + 1, bg);
    }

    let marker = if selected {
        skin.g.chevron_right
    } else {
        " "
    };
    card.print(&[Span::styled(marker, stb(p.text, bg))], 1, row);

    let run_text = runtime_label(s.started_at_ms, now_ms);
    let right_status = if s.progress < 0.3 { "starting" } else { "running" };

    let right_w = 12u16.min(card.width().saturating_sub(4));
    let right_x = if card.width() > right_w + 2 {
        card.width() - right_w - 2
    } else {
        card.width()
    };
    let content_x: u16 = 3;
    let content_w = if right_x > content_x + 2 {
        right_x - content_x - 2
    } else {
        0
    };

    let dot = format!("{} ", skin.g.dot_filled);
    let summary = session_summary(s, content_w);
    card.print(
        &[
            Span::styled(dot, st(dot_color, bg)),
            Span::styled(summary, stb(p.text, bg)),
        ],
        content_x,
        row,
    );

    let track_x = content_x + 4;
    let available_track = if right_x > track_x + 3 {
        right_x - track_x - 3
    } else {
        0
    };
    if available_track > 0 && row + 1 < card.height() {
        draw_session_track(card, track_x, row + 1, available_track, s.progress, skin, bg);
    }

    if right_x < card.width() {
        card.print(
            &[Span::styled(
                clip_codepoints(&run_text, right_w),
                stb(p.text, bg),
            )],
            right_x,
            row,
        );
        if row + 1 < card.height() {
            let color = if right_status == "starting" {
                p.muted
            } else {
                p.label
            };
            card.print(
                &[Span::styled(
                    clip_codepoints(right_status, right_w),
                    st(color, bg),
                )],
                right_x,
                row + 1,
            );
        }
    }
}

fn session_summary(s: &Session, content_w: u16) -> String {
    if content_w == 0 {
        return String::new();
    }
    let text = format!("{}   {}   {}", s.project_id, s.model, s.status_text);
    clip_codepoints(&text, content_w).to_string()
}

/// Paint a row's interior, sparing both border columns.
fn fill_row_interior(win: &mut Pane<'_>, row: u16, bg: ratatui::style::Color) {
    if row >= win.height() {
        return;
    }
    let mut cx = 1;
    while cx + 1 < win.width() {
        win.write_cell(cx, row, " ", bg_only(bg));
        cx += 1;
    }
}

fn draw_session_track(
    card: &mut Pane<'_>,
    x: u16,
    y: u16,
    w: u16,
    ratio: f32,
    skin: &Skin,
    bg: ratatui::style::Color,
) {
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = (w as f32 * clamped) as u16;
    for i in 0..w {
        let fg = if i < filled {
            skin.p.text
        } else {
            skin.p.border
        };
        card.write_cell(x + i, y, "─", st(fg, bg));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_lower_row(
    body: &mut Pane<'_>,
    skin: &Skin,
    data: &DashboardData<'_>,
    x: u16,
    y_in: u16,
    w: u16,
    h: u16,
    now_ms: i64,
) {
    if h < 4 || y_in >= body.height() {
        return;
    }
    let p = &skin.p;
    let col_w = w.saturating_sub(2) / 2;
    let right_x = x + col_w + 2;

    body.print(&[Span::styled("Recent projects", stb(p.text, p.bg))], x, y_in);
    body.print(
        &[Span::styled("Suggested actions", stb(p.text, p.bg))],
        right_x,
        y_in,
    );
    if col_w > 3 {
        body.print(
            &[Span::styled("3", st(p.label, p.bg))],
            right_x + col_w - 2,
            y_in,
        );
    }

    let start_y = y_in + 2;
    let content_h = h.saturating_sub(2);
    draw_project_cards(body, skin, data, x, start_y, col_w, content_h, now_ms);
    draw_suggested_actions(body, skin, right_x, start_y, col_w, content_h);
}

#[allow(clippy::too_many_arguments)]
fn draw_project_cards(
    body: &mut Pane<'_>,
    skin: &Skin,
    data: &DashboardData<'_>,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    now_ms: i64,
) {
    let cols: u16 = if w >= 56 { 4 } else { 2 };
    let gap: u16 = 1;
    let card_w = if w > (cols - 1) * gap {
        (w - (cols - 1) * gap) / cols
    } else {
        w / cols
    };
    let card_h: u16 = if h >= 5 && body.height() >= y + 5 { 5 } else { 4 };

    let limit = data.projects.len().min(4);
    for (i, proj) in data.projects.iter().take(limit).enumerate() {
        let i = i as u16;
        let ci = i % cols;
        let ri = i / cols;
        let cx = x + ci * (card_w + gap);
        let cy = y + ri * (card_h + 1);
        if cx + card_w > body.width() || cy + card_h > body.height() {
            continue;
        }
        draw_project_card(body, skin, cx, cy, card_w, card_h, proj, now_ms);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_project_card(
    body: &mut Pane<'_>,
    skin: &Skin,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    proj: &Project,
    now_ms: i64,
) {
    let p = &skin.p;
    let mut card = body.child(x, y, w, h);
    fill_bg(&mut card, p.surface);
    rounded_border(&mut card, p.border, p.surface);

    let dot_color = match proj.status {
        ProjectStatus::Active => p.live,
        ProjectStatus::Idle | ProjectStatus::Archived => p.inactive,
    };

    card.print(&[Span::styled(&*proj.name, stb(p.text, p.surface))], 2, 1);
    if card.width() >= 3 {
        let cw = card.width();
        card.write_cell(cw - 3, 1, skin.g.dot_filled, st(dot_color, p.surface));
    }

    let status_text = match proj.status {
        ProjectStatus::Active => format!("{} active", proj.active_sessions),
        ProjectStatus::Idle => "idle".to_string(),
        ProjectStatus::Archived => "archived".to_string(),
    };
    card.print(&[Span::styled(status_text, st(p.dim, p.surface))], 2, 2);

    if h > 4 {
        let touched = relative_touched_label(proj.touched_at_ms, now_ms);
        card.print(&[Span::styled(touched, st(p.label, p.surface))], 2, 3);
    }
}

/// Three hardcoded suggestions, exactly as the Zig build shipped them.
fn draw_suggested_actions(body: &mut Pane<'_>, skin: &Skin, x: u16, y: u16, w: u16, h: u16) {
    const ACTIONS: [(&str, &str, &str); 3] = [
        (
            "↺",
            "Resume archived: pencil",
            "Continue last session from 2d ago",
        ),
        ("◐", "Start daily review", "Summarize today across 3 agents"),
        ("↗", "Open Linear backlog", "7 tickets waiting in triage"),
    ];
    let p = &skin.p;
    let row_h: u16 = if h >= 11 && body.height() >= y + 11 { 4 } else { 3 };

    for (i, (icon, title, sub)) in ACTIONS.iter().enumerate() {
        let ay = y + (i as u16) * row_h;
        if ay + row_h > body.height() || ay + row_h > y + h {
            break;
        }
        let card_h = if row_h > 3 { row_h - 1 } else { row_h };
        let mut card = body.child(x, ay, w, card_h);
        fill_bg(&mut card, p.surface);
        rounded_border(&mut card, p.border, p.surface);

        if card.width() > 6 && card.height() > 1 {
            let mut icon_box = card.child(2, 1, 4, 1);
            fill_bg(&mut icon_box, p.surface_select);
            icon_box.print(&[Span::styled(*icon, st(p.muted, p.surface_select))], 1, 0);
        }
        card.print(&[Span::styled(*title, stb(p.text, p.surface))], 8, 1);
        if card.height() > 1 {
            card.print(&[Span::styled(*sub, st(p.dim, p.surface))], 8, 2);
        }
        if card.width() > 4 {
            let cw = card.width();
            card.print(
                &[Span::styled(skin.g.arrow_right, st(p.label, p.surface))],
                cw - 3,
                1,
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod testkit {
    use super::*;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    /// Render the whole screen into a fresh buffer.
    pub fn render_buffer(w: u16, h: u16, sessions: &[Session], selected: u32) -> Buffer {
        let cfg = crate::config::parse(crate::config::DEFAULT_YAML).unwrap();
        let skin = crate::theme::DEFAULT_SKIN;
        let projects = crate::state::derive_projects(sessions);
        let now = 1_700_000_000_000i64;
        let data = compute(&projects, sessions, "Valentin", "VD", now);

        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, w, h));
            render(&mut root, &cfg, &skin, &data, selected, now);
        }
        buf
    }

    pub fn lines_of(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf.cell((x, y)).unwrap().symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    /// Render and return the screen as text rows.
    pub fn render_lines(w: u16, h: u16, sessions: &[Session], selected: u32) -> Vec<String> {
        lines_of(&render_buffer(w, h, sessions, selected))
    }

    /// Rightmost column on `row` whose background differs from the page
    /// background — i.e. where the right-aligned cluster actually ends.
    pub fn last_styled_col(buf: &Buffer, row: u16) -> Option<u16> {
        let page_bg = crate::theme::DEFAULT.bg;
        (0..buf.area.width)
            .rev()
            .find(|&x| buf.cell((x, row)).unwrap().bg != page_bg)
    }

    pub fn sample_sessions(now: i64) -> Vec<Session> {
        let mk = |id: &str, project: &str, model: &str, status_text: &str, progress: f32, status| {
            Session {
                id: id.into(),
                project_id: project.into(),
                title: format!("{project} — {id}"),
                model: model.into(),
                backend: "claude".into(),
                branch: "main".into(),
                status,
                status_text: status_text.into(),
                progress,
                started_at_ms: now - 12 * 60_000,
                updated_at_ms: now - 60_000,
                tokens: 12_480,
                log: Vec::new(),
            }
        };
        vec![
            mk(
                "s-01",
                "~/code/sqlv",
                "opus-4.6",
                "editing src/main.rs",
                0.62,
                SessionStatus::Running,
            ),
            mk(
                "s-02",
                "~/code/sqlv",
                "sonnet-4.6",
                "writing tests",
                0.10,
                SessionStatus::Running,
            ),
            mk(
                "s-03",
                "~/code/dojo",
                "sonnet-4.6",
                "refactoring",
                0.30,
                SessionStatus::Completed,
            ),
        ]
    }
}

#[cfg(test)]
mod render_tests {
    use super::testkit::*;

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn renders_at_three_terminal_sizes_without_panicking() {
        for (w, h) in [(180u16, 48u16), (120, 40), (100, 24)] {
            let lines = render_lines(w, h, &sample_sessions(NOW), 0);
            assert_eq!(lines.len(), h as usize);
            assert!(lines.iter().all(|l| l.chars().count() == w as usize));
        }
    }

    #[test]
    fn renders_the_expected_landmarks() {
        let lines = render_lines(180, 48, &sample_sessions(NOW), 0);
        let all = lines.join("\n");
        assert!(all.contains("atelier"), "topbar brand missing");
        assert!(all.contains("All projects"));
        assert!(all.contains("OVERVIEW"));
        assert!(all.contains("Good "), "greeting missing");
        assert!(all.contains("Active sessions"));
        assert!(all.contains("Recent projects"));
        assert!(all.contains("Suggested actions"));
        assert!(all.contains("connected"));
        assert!(all.contains("new session"), "footer key hints missing");
    }

    #[test]
    fn only_running_sessions_are_listed() {
        let lines = render_lines(180, 48, &sample_sessions(NOW), 0);
        let all = lines.join("\n");
        assert!(all.contains("editing src/main.rs"));
        assert!(all.contains("writing tests"));
        // The completed session must not appear in the active list.
        assert!(!all.contains("refactoring"));
        // Header count reflects the running-only list.
        let header = lines.iter().find(|l| l.contains("Active sessions")).unwrap();
        assert!(header.contains("Active sessions  2"), "{header:?}");
    }

    #[test]
    fn selection_marker_tracks_the_running_only_index() {
        let first = render_lines(180, 48, &sample_sessions(NOW), 0);
        let second = render_lines(180, 48, &sample_sessions(NOW), 1);
        let marked = |lines: &[String]| -> usize {
            lines
                .iter()
                .position(|l| l.contains("› ●") || l.contains("›  ●"))
                .unwrap_or(usize::MAX)
        };
        assert_ne!(marked(&first), marked(&second));
    }

    #[test]
    fn topbar_right_cluster_is_flush_to_its_margin() {
        // Regression for the byte-length vs display-width bug: the Zig build
        // measured `● ` as 3 bytes rather than 2 columns, pushing this cluster
        // two columns left of the intended 3-column margin.
        let w = 180u16;
        let buf = render_buffer(w, 48, &sample_sessions(NOW), 0);
        // Topbar content sits on row 1 when the bar is 3 rows tall.
        let last = last_styled_col(&buf, 1).expect("topbar cluster present");
        assert_eq!(
            last,
            w - 4,
            "avatar chip should end 3 columns from the right edge"
        );
    }

    #[test]
    fn footer_right_cluster_is_flush_to_its_margin() {
        let w = 180u16;
        let buf = render_buffer(w, 48, &sample_sessions(NOW), 0);
        let lines = lines_of(&buf);
        let row = lines
            .iter()
            .position(|l| l.contains("connected"))
            .expect("footer present") as u16;
        // The footer host text is fg-styled on the page background, so measure
        // the printed glyphs rather than the background.
        let last_glyph = (0..w)
            .rev()
            .find(|&x| buf.cell((x, row)).unwrap().symbol() != " ")
            .expect("footer text present");
        assert_eq!(last_glyph, w - 4);
    }

    #[test]
    fn empty_state_draws_no_session_card() {
        let lines = render_lines(180, 48, &[], 0);
        let all = lines.join("\n");
        assert!(all.contains("Active sessions"));
        assert!(all.contains("You have 0 agents running across 0 projects."));
    }

    #[test]
    fn renders_at_pathological_sizes_without_overflowing() {
        // Release builds keep overflow checks on (see Cargo.toml), so a u16
        // underflow in the layout maths panics here rather than painting
        // garbage on a small terminal.
        let sessions = sample_sessions(NOW);
        for w in [0u16, 1, 2, 3, 4, 6, 9, 14, 20, 40, 56, 78, 100, 120, 240] {
            for h in [0u16, 1, 2, 3, 4, 6, 9, 16, 18, 24, 30, 34, 42, 48] {
                for sel in [0u32, 1, 99] {
                    let _ = render_lines(w, h, &sessions, sel);
                    let _ = render_lines(w, h, &[], sel);
                }
            }
        }
    }

    #[test]
    fn narrow_terminal_still_renders_the_hero() {
        let lines = render_lines(100, 24, &sample_sessions(NOW), 0);
        let all = lines.join("\n");
        assert!(all.contains("OVERVIEW"));
        assert!(all.contains("Good "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_for_returns_expected_labels() {
        assert_eq!(greeting_for(3 * 3600), "night");
        assert_eq!(greeting_for(9 * 3600), "morning");
        assert_eq!(greeting_for(14 * 3600), "afternoon");
        assert_eq!(greeting_for(20 * 3600), "evening");
    }

    #[test]
    fn initials_of_picks_letters_per_word_boundary() {
        assert_eq!(initials_of("valentin dosimont"), "VD");
        assert_eq!(initials_of(""), "?");
    }

    #[test]
    fn initials_of_falls_back_to_first_two_chars_for_one_word() {
        assert_eq!(initials_of("valentindosimont"), "VA");
    }

    #[test]
    fn split_spend_text_separates_amount_and_label() {
        assert_eq!(split_spend_text("$2.40 today"), ("$2.40", "today"));
        assert_eq!(split_spend_text("$2.40"), ("$2.40", ""));
    }

    #[test]
    fn compute_body_layout_keeps_sections_ordered_on_tall_terminals() {
        let l = compute_body_layout(240, 43);
        assert!(l.hero_y + l.hero_h <= l.stats_y);
        assert!(l.stats_y + l.stats_h <= l.active_y);
        assert!(l.active_y + l.active_h <= l.lower_y);
        assert!(l.lower_y + l.lower_h <= 43);
        assert!(l.active_h >= 14);
        assert!(l.lower_h >= 7);
    }

    #[test]
    fn compute_body_layout_stays_bounded_on_short_terminals() {
        let l = compute_body_layout(100, 24);
        assert!(l.stats_y + l.stats_h <= 24);
        assert!(l.active_y <= 24);
        assert!(l.lower_y >= l.active_y);
        assert!(l.lower_y + l.lower_h <= 24);
    }

    #[test]
    fn runtime_label_uses_compact_hour_format() {
        let now = 1_000_000_000i64;
        let started = now - (2 * 3600 + 9 * 60 + 30) * 1000;
        assert_eq!(runtime_label(started, now), "2h09");
        assert_eq!(runtime_label(now - 12 * 60_000, now), "12m");
        assert_eq!(runtime_label(now + 5000, now), "0m");
    }

    #[test]
    fn relative_touched_label_uses_compact_units() {
        let now = 1_000_000_000i64;
        assert_eq!(
            relative_touched_label(now - 5 * 60_000, now),
            "touched 5m ago"
        );
        assert_eq!(
            relative_touched_label(now - 3 * 3_600_000, now),
            "touched 3h ago"
        );
        // Sub-minute floors to 1m rather than reading "0m".
        assert_eq!(relative_touched_label(now - 500, now), "touched 1m ago");
        assert_eq!(relative_touched_label(now - 2 * DAY_MS, now), "touched 2d ago");
    }

    #[test]
    fn tokens_format_scales_units() {
        assert_eq!(tokens_format(999), "999");
        assert_eq!(tokens_format(12_480), "12k");
        assert_eq!(tokens_format(1_200_000), "1.2M");
    }

    #[test]
    fn count_active_projects_counts_distinct_running_projects() {
        let s = |id: &str, project: &str, status| Session {
            id: id.into(),
            project_id: project.into(),
            title: String::new(),
            model: String::new(),
            backend: String::new(),
            branch: String::new(),
            status,
            status_text: String::new(),
            progress: 0.0,
            started_at_ms: 0,
            updated_at_ms: 0,
            tokens: 0,
            log: Vec::new(),
        };
        let sessions = vec![
            s("a", "p1", SessionStatus::Running),
            s("b", "p1", SessionStatus::Running),
            s("c", "p2", SessionStatus::Running),
            s("d", "p3", SessionStatus::Completed),
        ];
        assert_eq!(count_running(&sessions), 3);
        assert_eq!(count_active_projects(&sessions), 2);
    }
}

#[cfg(test)]
mod visual {
    #[test]
    #[ignore]
    fn print_frame() {
        let now = 1_700_000_000_000;
        for l in super::testkit::render_lines(120, 40, &super::testkit::sample_sessions(now), 0) {
            println!("|{l}|");
        }
    }
}
