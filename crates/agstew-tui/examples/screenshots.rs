//! Render README screenshots from the real TUI renderer into SVG files.
//!
//! ```bash
//! cargo run -p agstew-tui --example screenshots -- docs/images
//! ```
//!
//! Every scene is drawn with `render::draw_workspace` on demo data (no daemon, no real paths),
//! then each terminal cell is written out as SVG, so the images always match the actual UI.

use agstew_proto::{
    CardGridLayout, PaneSlot, ScreenRun, ScreenSnapshot, SessionColumn, SessionMoveTarget,
    TaskInfo, TaskRole, TaskStatus, TermColor, WorkGroupInfo, CELL_BOLD,
};
use agstew_tui::render::{
    draw_workspace, set_theme, ContextAction, ContextMenu, ContextMenuItem, InputMode,
    PromptModal, RenderView, UiPreferences,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const COLS: u16 = 132;
const ROWS: u16 = 38;
const CELL_W: f32 = 8.4;
const CELL_H: f32 = 18.0;
const DEFAULT_FG: &str = "#d4d4dc";
const DEFAULT_BG: &str = "#1e2030";

/// Mirrors the built-in adapters' `card_label()`.
fn card_label(agent: &str) -> Option<&'static str> {
    match agent {
        "claude" => Some("Claude Code"),
        "codex" => Some("Codex"),
        "agy" => Some("Antigravity"),
        "opencode" => Some("OpenCode"),
        _ => None,
    }
}

fn task(id: &str, role: TaskRole, title: &str, status: TaskStatus, summary: &str, agent: &str) -> TaskInfo {
    TaskInfo {
        id: format!("g1.{id}"),
        group_id: "g1".into(),
        parent_id: (role == TaskRole::Worker).then(|| "g1.t1".to_string()),
        role,
        title: title.into(),
        status,
        summary: summary.into(),
        // A plain shell task has no agent registered (its card shows only the status).
        agent_id: (agent != "shell").then(|| agent.to_string()),
        agent_label: card_label(agent).map(str::to_string),
        command: vec![agent.into()],
        cwd: "~/code/shop-api".into(),
        worktree_name: None,
        worktree_path: None,
        pinned: true,
        unread_count: 0,
        alive: true,
        waiting_on_mailbox: false,
        exit_code: None,
        created_at_ms: 0,
    }
}

fn demo_groups() -> Vec<WorkGroupInfo> {
    let mut main = task("t1", TaskRole::Steward, "Main", TaskStatus::Idle, "Coordinating 3 subtasks", "claude");
    main.unread_count = 1;
    let mut api = task("t2", TaskRole::Worker, "API refactor", TaskStatus::Running, "Splitting handlers", "claude");
    api.worktree_name = Some("api-refactor".into());
    let tests = task("t3", TaskRole::Worker, "Integration tests", TaskStatus::Running, "cargo test --workspace", "shell");
    let mut docs = task("t4", TaskRole::Worker, "Docs pass", TaskStatus::Done, "README updated", "codex");
    docs.pinned = false;
    let mut perf = task("t5", TaskRole::Worker, "Perf audit", TaskStatus::Blocked, "Needs DB access?", "agy");
    perf.pinned = false;
    let shop = WorkGroupInfo {
        id: "g1".into(),
        name: "shop-api".into(),
        root_dir: "~/code/shop-api".into(),
        steward_id: "g1.t1".into(),
        tasks: vec![main, api, tests, docs, perf],
        card_grid: CardGridLayout {
            rows: vec![["t1", "t2", "t3", "t4", "t5"].iter().map(|t| format!("g1.{t}")).collect()],
            preferred_rows: 1,
        },
        session_columns: vec![
            SessionColumn { panes: vec![PaneSlot::new("g1.t1".into())], weight: 120, page: 0 },
            SessionColumn {
                panes: vec![PaneSlot::new("g1.t2".into()), PaneSlot::new("g1.t3".into())],
                weight: 100,
                page: 0,
            },
        ],
        preview_task_id: None,
        preview_weight: 100,
        created_at_ms: 0,
        activity_seq: 0,
        seen_seq: 0,
    };
    let mut web = shop.clone();
    web.id = "g2".into();
    web.name = "web-ui".into();
    // A background group with updates the user has not looked at yet: its tab shows the red dot.
    web.activity_seq = 1;
    vec![shop, web]
}

/// Build a screen from `(text, fg, bold)` lines.
fn screen(task_id: &str, lines: &[(&str, TermColor, bool)]) -> ScreenSnapshot {
    let rows = 30u16;
    let mut out: Vec<Vec<ScreenRun>> = lines
        .iter()
        .map(|(text, fg, bold)| {
            vec![ScreenRun {
                text: (*text).to_string(),
                width: text.chars().count() as u16,
                fg: *fg,
                bg: TermColor::Default,
                flags: if *bold { CELL_BOLD } else { 0 },
            }]
        })
        .collect();
    out.resize(rows as usize, Vec::new());
    ScreenSnapshot {
        task_id: task_id.into(),
        rows,
        cols: 120,
        cursor_row: lines.len() as u16,
        cursor_col: 2,
        hide_cursor: true,
        scrollback_offset: 0,
        alternate_screen: false,
        mouse_protocol: false,
        lines: out,
    }
}

fn demo_screens() -> HashMap<String, ScreenSnapshot> {
    let d = TermColor::Default;
    let blue = TermColor::Idx(111);
    let amber = TermColor::Idx(214);
    let green = TermColor::Idx(114);
    let gray = TermColor::Idx(245);
    let mut m = HashMap::new();
    m.insert(
        "g1.t1".into(),
        screen(
            "g1.t1",
            &[
                ("> Split the order service refactor into parallel subtasks", blue, true),
                ("", d, false),
                ("● Spawned 3 subtasks:", d, false),
                ("  t2  API refactor       claude  (worktree api-refactor)", gray, false),
                ("  t3  Integration tests  shell", gray, false),
                ("  t5  Perf audit         agy", gray, false),
                ("", d, false),
                ("● Monitor  agstew watch", amber, false),
                ("  [seq=4] event=report from=g1.t4(Docs pass) status=done", gray, false),
                ("  [seq=5] event=report from=g1.t5(Perf audit) status=blocked", gray, false),
                ("", d, false),
                ("t5 asks whether it may use the staging DB. Replying via mailbox.", d, false),
                ("● Ran agstew reply t5 \"Yes, read-only staging replica\"", green, false),
            ],
        ),
    );
    m.insert(
        "g1.t2".into(),
        screen(
            "g1.t2",
            &[
                ("● Reading src/handlers/orders.rs", amber, false),
                ("● Edited 4 files (+182 −240)", green, false),
                ("  src/handlers/orders.rs", gray, false),
                ("  src/handlers/payments.rs", gray, false),
                ("✻ Running cargo check…", blue, false),
            ],
        ),
    );
    m.insert(
        "g1.t3".into(),
        screen(
            "g1.t3",
            &[
                ("$ cargo test --workspace", d, true),
                ("   Compiling shop-api v0.4.0", green, false),
                ("test orders::create_and_cancel ... ok", d, false),
                ("test payments::refund_flow ... ok", d, false),
                ("test result: ok. 128 passed; 0 failed", green, true),
            ],
        ),
    );
    m
}

fn idx_to_hex(i: u8) -> String {
    const BASE: [&str; 16] = [
        "#1e2030", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#c8ccd4",
        "#5c6370", "#ff7b86", "#b5e48c", "#ffd479", "#82c4ff", "#e0a0ff", "#7fdbe6", "#ffffff",
    ];
    match i {
        0..=15 => BASE[i as usize].to_string(),
        16..=231 => {
            let n = i - 16;
            let lv = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            format!("#{:02x}{:02x}{:02x}", lv(n / 36), lv((n / 6) % 6), lv(n % 6))
        }
        _ => {
            let g = 8 + (i - 232) * 10;
            format!("#{g:02x}{g:02x}{g:02x}")
        }
    }
}

fn color_hex(c: Color, fallback: &str) -> String {
    match c {
        Color::Reset => fallback.to_string(),
        Color::Black => idx_to_hex(0),
        Color::Red => idx_to_hex(1),
        Color::Green => idx_to_hex(2),
        Color::Yellow => idx_to_hex(3),
        Color::Blue => idx_to_hex(4),
        Color::Magenta => idx_to_hex(5),
        Color::Cyan => idx_to_hex(6),
        Color::Gray => idx_to_hex(7),
        Color::DarkGray => idx_to_hex(8),
        Color::LightRed => idx_to_hex(9),
        Color::LightGreen => idx_to_hex(10),
        Color::LightYellow => idx_to_hex(11),
        Color::LightBlue => idx_to_hex(12),
        Color::LightMagenta => idx_to_hex(13),
        Color::LightCyan => idx_to_hex(14),
        Color::White => idx_to_hex(15),
        Color::Indexed(i) => idx_to_hex(i),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Write a ratatui buffer as an SVG "screenshot" with a window frame.
fn buffer_to_svg(buf: &Buffer, title: &str) -> String {
    let (w, h) = (buf.area.width, buf.area.height);
    let bar = 28.0;
    let (pw, ph) = (w as f32 * CELL_W + 24.0, h as f32 * CELL_H + bar + 16.0);
    let mut svg = String::new();
    let _ = write!(
        svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{pw:.0}" height="{ph:.0}" viewBox="0 0 {pw:.0} {ph:.0}" font-family="SF Mono, Menlo, Consolas, 'DejaVu Sans Mono', monospace" font-size="14">
<rect width="100%" height="100%" rx="10" fill="{DEFAULT_BG}"/>
<rect width="100%" height="{bar}" rx="10" fill="#2a2c3d"/><rect y="18" width="100%" height="10" fill="#2a2c3d"/>
<circle cx="18" cy="14" r="6" fill="#ff5f57"/><circle cx="38" cy="14" r="6" fill="#febc2e"/><circle cx="58" cy="14" r="6" fill="#28c840"/>
<text x="{cx:.0}" y="19" fill="#9aa0b4" font-size="13" text-anchor="middle">{title}</text>
<g transform="translate(12 {oy:.0})">
"##,
        cx = pw / 2.0,
        oy = bar + 6.0,
        title = esc(title)
    );
    // Backgrounds (merged horizontally per row).
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let cell = &buf[(x, y)];
            let rev = cell.modifier.contains(Modifier::REVERSED);
            let bg = if rev { color_hex(cell.fg, DEFAULT_FG) } else { color_hex(cell.bg, DEFAULT_BG) };
            let mut run = 1;
            while x + run < w {
                let c = &buf[(x + run, y)];
                let r2 = c.modifier.contains(Modifier::REVERSED);
                let b2 = if r2 { color_hex(c.fg, DEFAULT_FG) } else { color_hex(c.bg, DEFAULT_BG) };
                if b2 != bg {
                    break;
                }
                run += 1;
            }
            if bg != DEFAULT_BG {
                let _ = writeln!(
                    svg,
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{bg}"/>"#,
                    x as f32 * CELL_W,
                    y as f32 * CELL_H,
                    run as f32 * CELL_W + 0.3,
                    CELL_H + 0.6
                );
            }
            x += run;
        }
    }
    // Glyphs, one per cell so wide chars and box drawing stay on the grid.
    for y in 0..h {
        for x in 0..w {
            let cell = &buf[(x, y)];
            let sym = cell.symbol();
            if sym.trim().is_empty() {
                continue;
            }
            let rev = cell.modifier.contains(Modifier::REVERSED);
            let fg = if rev { color_hex(cell.bg, DEFAULT_BG) } else { color_hex(cell.fg, DEFAULT_FG) };
            let bold = cell.modifier.contains(Modifier::BOLD);
            let dim = cell.modifier.contains(Modifier::DIM);
            if let Some(path) = box_path(sym, x as f32 * CELL_W, y as f32 * CELL_H) {
                let heavy = matches!(sym, "┃" | "━");
                let _ = writeln!(
                    svg,
                    r#"<path d="{path}" stroke="{fg}" stroke-width="{}" fill="none"{}/>"#,
                    if heavy { 2.4 } else { 1.2 },
                    if dim { r#" opacity="0.6""# } else { "" }
                );
                continue;
            }
            let _ = writeln!(
                svg,
                r#"<text x="{:.1}" y="{:.1}" fill="{fg}"{}{}>{}</text>"#,
                x as f32 * CELL_W,
                y as f32 * CELL_H + 13.5,
                if bold { r#" font-weight="bold""# } else { "" },
                if dim { r#" opacity="0.6""# } else { "" },
                esc(sym)
            );
        }
    }
    svg.push_str("</g>\n</svg>\n");
    svg
}

/// Box-drawing glyphs as grid-aligned line segments, so borders stay continuous whatever the
/// viewer's font metrics are.
fn box_path(sym: &str, x: f32, y: f32) -> Option<String> {
    let (cx, cy) = (x + CELL_W / 2.0, y + CELL_H / 2.0);
    let (l, r, t, b) = (x, x + CELL_W, y, y + CELL_H);
    let h = format!("M{l:.1} {cy:.1}H{r:.1}");
    let v = format!("M{cx:.1} {t:.1}V{b:.1}");
    Some(match sym {
        "─" | "━" => h,
        "│" | "┃" => v,
        "┌" => format!("M{r:.1} {cy:.1}H{cx:.1}V{b:.1}"),
        "┐" => format!("M{l:.1} {cy:.1}H{cx:.1}V{b:.1}"),
        "└" => format!("M{r:.1} {cy:.1}H{cx:.1}V{t:.1}"),
        "┘" => format!("M{l:.1} {cy:.1}H{cx:.1}V{t:.1}"),
        "├" => format!("{v}M{cx:.1} {cy:.1}H{r:.1}"),
        "┤" => format!("{v}M{cx:.1} {cy:.1}H{l:.1}"),
        "┬" => format!("{h}M{cx:.1} {cy:.1}V{b:.1}"),
        "┴" => format!("{h}M{cx:.1} {cy:.1}V{t:.1}"),
        _ => return None,
    })
}

struct Scene<'a> {
    file: &'a str,
    title: &'a str,
    theme: &'a str,
    groups: Vec<WorkGroupInfo>,
    modal: Option<PromptModal>,
    menu: Option<ContextMenu>,
    mode: InputMode,
    notice: Option<&'a str>,
}

fn render_scene(scene: &Scene, screens: &HashMap<String, ScreenSnapshot>, out: &Path) {
    set_theme(scene.theme);
    let prefs = UiPreferences::default();
    let mut terminal = Terminal::new(TestBackend::new(COLS, ROWS)).expect("test backend");
    terminal
        .draw(|f| {
            let view = RenderView {
                groups: &scene.groups,
                active_group_idx: 0,
                selected_task_id: Some("g1.t2"),
                focused_pane_task_id: Some("g1.t1"),
                mode: scene.mode,
                card_scroll_col: 0,
                session_page: 0,
                screens,
                selection: None,
                prefs: &prefs,
                drag_source: None,
                drop_preview: None,
                modal: scene.modal.as_ref(),
                context_menu: scene.menu.as_ref(),
                status_notice: scene.notice,
            };
            draw_workspace(f, &view);
        })
        .expect("draw");
    let svg = buffer_to_svg(terminal.backend().buffer(), scene.title);
    let path = out.join(scene.file);
    std::fs::write(&path, svg).expect("write svg");
    println!("wrote {}", path.display());
}

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "docs/images".into()));
    std::fs::create_dir_all(&out).expect("create output dir");
    let screens = demo_screens();
    let groups = demo_groups();

    let mut paged = groups.clone();
    paged[0].session_columns[1].page = 1;
    paged[0].session_columns.push(SessionColumn {
        panes: vec![PaneSlot::new("g1.t4".into())],
        weight: 100,
        page: 1,
    });

    let menu = ContextMenu {
        anchor_x: 44,
        anchor_y: 18,
        title: "t1 · Main".into(),
        items: ["Copy", "Split Right", "Split Down", "Unpin", "Rename…", "Close Group"]
            .iter()
            .map(|l| ContextMenuItem {
                label: (*l).into(),
                action: ContextAction::ClosePreview,
            })
            .collect(),
        selected: 1,
    };

    let scenes = vec![
        Scene {
            file: "overview.svg",
            title: "agstew — shop-api",
            theme: "slate",
            groups: groups.clone(),
            modal: None,
            menu: None,
            mode: InputMode::Normal,
            notice: None,
        },
        Scene {
            file: "page-layout.svg",
            title: "agstew — session pages",
            theme: "slate",
            groups: paged,
            modal: Some(PromptModal::PageLayout),
            menu: None,
            mode: InputMode::Normal,
            notice: None,
        },
        Scene {
            file: "context-menu.svg",
            title: "agstew — right-click menu",
            theme: "violet",
            groups: groups.clone(),
            modal: None,
            menu: Some(menu),
            mode: InputMode::Normal,
            notice: None,
        },
        Scene {
            file: "new-task.svg",
            title: "agstew — new task",
            theme: "slate",
            groups: groups.clone(),
            modal: Some(PromptModal::SpawnTask {
                title: "checkout flow".into(),
                agent_idx: 1,
                command: "Implement the new checkout endpoint".into(),
                use_worktree: true,
                worktree: "checkout-flow".into(),
                pin: true,
                placement: None::<SessionMoveTarget>,
                active_field: 4,
            }),
            menu: None,
            mode: InputMode::Normal,
            notice: None,
        },
    ];
    for scene in &scenes {
        render_scene(scene, &screens, &out);
    }
}
