//! Render README screenshots from the real TUI renderer into SVG files.
//!
//! ```bash
//! cargo run -p agstew-tui --example screenshots -- docs/images
//! ```
//!
//! Every scene is drawn with `render::draw_workspace` on demo data (no daemon, no real paths),
//! then each terminal cell is written out as SVG (`agstew_tui::snapshot`, the same code as
//! `agstew screenshot --format svg`), so the images always match the actual UI.

use agstew_proto::{
    CardGridLayout, Notification, NotificationKind, NotificationSource, NotificationStatus, PaneSlot, ScreenRun, ScreenSnapshot, SessionColumn, SessionMoveTarget,
    TaskInfo, TaskRole, TaskStatus, TermColor, WorkGroupInfo, CELL_BOLD,
};
use agstew_tui::render::{
    draw_workspace, set_theme, ContextAction, ContextMenu, ContextMenuItem, InputMode, NotifPanel,
    PromptModal, RenderView, UiPreferences,
};
use agstew_tui::snapshot::buffer_to_svg;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const COLS: u16 = 132;
const ROWS: u16 = 38;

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
        agent_session: None,
        restored: None,
        model: None,
        effort: None,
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
    let mut shop = WorkGroupInfo {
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
        notifications: Vec::new(),
    };
    let mut web = shop.clone();
    web.id = "g2".into();
    web.name = "web-ui".into();
    // Done reports reaching Main become info notifications: a `●` on the tab and the card.
    shop.notifications = vec![note(
        1,
        "g1.t4",
        "Docs pass",
        NotificationKind::Info,
        NotificationSource::Report,
        "README updated",
        "README updated\n\nRewrote the Quick start and the CLI reference; every example was run against a fresh install.",
        9,
    )];
    web.notifications = vec![note(
        2,
        "g2.t1",
        "Main",
        NotificationKind::Info,
        NotificationSource::Report,
        "Dark mode shipped",
        "Dark mode shipped",
        4,
    )];
        vec![shop, web]
}

/// A notification raised `minutes_ago` minutes before the capture.
#[allow(clippy::too_many_arguments)]
fn note(
    id: u64,
    task_id: &str,
    task_title: &str,
    kind: NotificationKind,
    source: NotificationSource,
    title: &str,
    body: &str,
    minutes_ago: u64,
) -> Notification {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Notification {
        id,
        group_id: task_id.split('.').next().unwrap_or("g1").into(),
        task_id: task_id.into(),
        task_title: task_title.into(),
        kind,
        source,
        title: title.into(),
        body: body.into(),
        created_at_ms: now.saturating_sub(minutes_ago * 60_000),
        status: NotificationStatus::Open,
        handled_by: None,
        handled_reason: None,
        handled_at_ms: None,
    }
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

    // The notification center: a decision Main raised for the user, above the infos.
    let mut notified = groups.clone();
    notified[0].notifications.insert(
        0,
        note(
            3,
            "g1.t2",
            "API refactor",
            NotificationKind::Decision,
            NotificationSource::Steward,
            "Ship the order API refactor behind a feature flag?",
            "t2 split the order handlers into orders.rs and payments.rs (+182 −240) and all 128 tests pass.\n\
             Two ways to release it:\n\
             1. Behind the `new_orders` flag: safe rollback, but both paths stay in the code for a sprint.\n\
             2. Directly: simpler code, rollback means a revert.\n\n\
             Answer in Main's session; I'll mark this handled once you decide.",
            2,
        ),
    );
    let panel = NotifPanel {
        selected_id: Some(3),
        items: notified.iter().flat_map(|g| g.notifications.clone()).collect(),
        ..NotifPanel::default()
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
            file: "notifications.svg",
            title: "agstew — notifications",
            theme: "slate",
            groups: notified,
            modal: Some(PromptModal::Notifications(panel)),
            menu: None,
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
