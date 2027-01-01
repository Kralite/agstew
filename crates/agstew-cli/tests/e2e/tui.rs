//! The real TUI (`agstew_tui::HeadlessTui` = the production `TuiApp` state machine + renderer
//! drawing into an in-memory terminal) attached to a live daemon with fake agents. Covers what the
//! user sees — tabs, badges, cards, session panes with live PTY content, modals, menus, status
//! bar — and what the user does: keyboard, clicks, right-click menus, drags, focus pass-through,
//! scrollback, resizing, detach / re-attach.

use crate::support::{as_task, runner::Test, E2e};
use agstew_proto::{NotificationHandler, NotificationKind, RpcRequest, RpcResponse, TaskStatus};
use agstew_server::UdsClient;
use agstew_tui::render::{InputMode, PromptModal};
use agstew_tui::HeadlessTui;
use crossterm::event::{KeyCode, KeyModifiers, MouseEventKind};
use std::time::{Duration, Instant};

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "tui";
        renders_tabs_badges_cards_and_live_agent_sessions,
        click_preview_pin_split_unsplit_and_unpin,
        terminal_focus_passes_keystrokes_and_modified_enter_to_agents,
        modals_spawn_rename_settings_keybindings_and_confirm_close,
        right_click_menus_quick_spawn_split_and_close,
        drag_reorders_cards_splits_panes_and_resizes_columns,
        detach_and_reattach_restore_the_same_workspace,
        window_resize_scrollback_and_alternate_screen_apps,
        two_tuis_of_different_widths_share_ptys_and_the_one_in_use_sizes_them,
        pages_pane_buttons_theme_and_worktree_checkbox,
        close_dialog_offers_worktree_removal_based_on_its_state,
        text_fields_edit_at_the_cursor,
        main_window_border_has_its_own_accent,
        notification_center_badges_and_panel,
        notification_center_long_text_and_small_terminals,
        notification_center_two_clients_and_cli_stay_in_sync,
        notifications_switch_in_settings_and_the_center,
        status_bar_path_keeps_clear_of_the_hint,
        show_opens_an_image_overlay_and_esc_closes_it,
        tui_on_a_daemon_without_plugins_never_asks_for_plugin_rules,
        plugin_markers_draw_inline_images_that_follow_the_text,
        clicking_an_inline_picture_opens_a_zoomable_overlay,
    ]
}

const W: u16 = 160;
const H: u16 = 48;

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

async fn attach(e: &E2e) -> HeadlessTui {
    let mut t = HeadlessTui::attach(&e.sock, &e.project.display().to_string(), W, H)
        .await
        .expect("attach headless TUI");
    t.disable_auto_copy();
    t
}

/// Keep ticking (refresh + redraw) until `cond` holds; dumps the screen on timeout.
async fn until(t: &mut HeadlessTui, what: &str, mut cond: impl FnMut(&HeadlessTui) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        t.tick().await.unwrap();
        if cond(t) {
            return;
        }
        if Instant::now() > deadline {
            panic!("TUI never showed: {what}\n----- screen -----\n{}\n------------------", t.text());
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

async fn see(t: &mut HeadlessTui, needle: &str) {
    until(t, needle, |t| t.contains(needle)).await;
}

async fn click_text(t: &mut HeadlessTui, needle: &str) {
    let (x, y) = t.find(needle).unwrap_or_else(|| panic!("{needle:?} not on screen:\n{}", t.text()));
    t.click(x, y).await.unwrap();
}

/// Pick a context-menu entry by label using the keyboard (exercises menu navigation).
async fn choose(t: &mut HeadlessTui, label: &str) {
    let menu = t.context_menu().unwrap_or_else(|| panic!("no context menu open:\n{}", t.text()));
    let labels: Vec<String> = menu.items.iter().map(|i| i.label.clone()).collect();
    let idx = labels.iter().position(|l| l == label).unwrap_or_else(|| panic!("{label:?} not in {labels:?}"));
    let steps = (idx + labels.len() - menu.selected) % labels.len();
    for _ in 0..steps {
        t.key(KeyCode::Down).await.unwrap();
    }
    t.key(KeyCode::Enter).await.unwrap();
}

/// Layout / lifecycle commands require the tmux-style `Ctrl-b` prefix.
async fn prefixed(t: &mut HeadlessTui, ch: char) {
    t.key_mod(KeyCode::Char('b'), KeyModifiers::CONTROL).await.unwrap();
    let mods = if ch.is_ascii_uppercase() { KeyModifiers::SHIFT } else { KeyModifiers::NONE };
    t.key_mod(KeyCode::Char(ch), mods).await.unwrap();
}

/// The TUI displays group-scoped task ids in their short form (`g1.t2` → `t2`).
fn sid(id: &str) -> &str {
    agstew_proto::short_task_id(id)
}

fn menu_labels(t: &HeadlessTui) -> Vec<String> {
    t.context_menu().map(|m| m.items.iter().map(|i| i.label.clone()).collect()).unwrap_or_default()
}

fn columns(e: &E2e, g: &str) -> Vec<Vec<String>> {
    e.group(g).session_columns.iter().map(|c| c.panes.iter().map(|p| p.task_id.clone()).collect()).collect()
}

pub fn renders_tabs_badges_cards_and_live_agent_sessions() {
    let e = E2e::builder("tui-render").git_repo().build();
    let (g, s) = e.group_new("alpha", Some("claude"), &[]);
    let st = as_task(&g, &s, None);
    let codex = e.spawn(Some(st), &["-t", "codex worker", "--agent", "codex", "--pin"]);
    let agy = e.spawn(Some(st), &["-t", "agy worker", "--agent", "agy"]);
    let oc = e.spawn(Some(st), &["-t", "oc worker", "--agent", "opencode", "--worktree", "feat-x"]);
    e.wait_log(&codex.id, "[fake:codex] READY");
    e.ok_as(Some(as_task(&g, &agy.id, Some(&s))), &["report", "--status", "blocked", "need creds"]);

    block_on(async {
        let mut t = attach(&e).await;
        // Tab bar: the name only — a blocked task is no badge (only open decision notifications
        // are, see `notification_center_*`), no agent-mailbox ✉N count; buttons.
        see(&mut t, " 1:alpha ").await;
        see(&mut t, "▲ BLOCK · Antigravity").await;
        assert!(!t.contains("1:alpha !") && !t.contains("1:alpha ●"), "{}", t.text());
        assert!(t.contains("[+]") && t.contains("⎋"), "{}", t.text());
        // Brand carries this build's version (the TUI binary's own, as `agstew --version`).
        let version = e.ok(&["--version"]).trim().trim_start_matches("agstew ").to_string();
        assert_eq!(version, env!("AGSTEW_BUILD_VERSION"));
        assert!(
            t.lines()[0].starts_with(&format!(" agstew v{version} ")),
            "{}",
            t.text()
        );
        // Cards: steward star, titles, agent labels, worktree badge, status tags, summary, + card.
        for needle in [
            format!("🏠 {} · Main", sid(&s)),
            format!("{} · codex worker", sid(&codex.id)),
            format!("{} · agy worker", sid(&agy.id)),
            format!("{} · oc worker", sid(&oc.id)),
            "⎇ feat-x".to_string(),
            // Agent label after each card's status tag (friendly adapter name).
            " · Claude Code".to_string(),
            " · Codex".to_string(),
            " · OpenCode".to_string(),
            "▲ BLOCK · Antigravity".to_string(),
            "need creds".to_string(),
            "New Task".to_string(),
        ] {
            assert!(t.contains(&needle), "missing {needle:?}:\n{}", t.text());
        }
        // The directory row holds only the path (no agent label in front of it), and the
        // latest command / summary sits on its own row below the status.
        assert!(!t.contains("Codex · /") && !t.contains("Codex · ~"), "{}", t.text());
        assert!(!t.contains("BLOCK · need creds"), "{}", t.text());
        assert!(
            t.lines().iter().any(|l| l.contains("│need creds")),
            "summary on its own card row:\n{}",
            t.text()
        );
        // Session panes: steward home column + pinned codex, both showing live PTY content.
        assert!(t.contains(&format!("🏠 {} · Main", sid(&s))) && t.contains(&format!("📌 {} · codex worker", sid(&codex.id))), "{}", t.text());
        see(&mut t, &format!("[fake:claude] READY task={s} role=steward")).await;
        see(&mut t, &format!("[fake:codex] READY task={} role=worker", codex.id)).await;
        assert!(t.contains(" NORMAL ") && t.contains("Ctrl-b q Detach"), "{}", t.text());
        assert!(t.contains(&e.project.display().to_string()), "status bar shows group root");

        // Every visible PTY is resized to exactly its pane's inner area.
        let panes = t.hit_map().panes.clone();
        assert_eq!(panes.len(), 2);
        for p in &panes {
            let scr = t.screen(&p.task_id).expect("screen snapshot");
            assert_eq!((scr.rows, scr.cols), (p.inner_rect.height, p.inner_rect.width), "pane {}", p.task_id);
        }

        // Live state changes appear without any user input.
        e.ok_as(Some(as_task(&g, &codex.id, Some(&s))), &["update", "--status", "done", "--summary", "all green"]);
        e.ok(&["inbox", "--task", &s]);
        until(&mut t, "done", |t| {
            t.contains("✓ DONE · Codex") && t.contains("│all green")
        })
        .await;
        assert!(
            !t.contains("✉"),
            "agent mailbox counts are not shown to the user:\n{}",
            t.text()
        );
        e.send(&codex.id, "@print LIVE_PANE_UPDATE");
        see(&mut t, "LIVE_PANE_UPDATE").await;
    });
}

pub fn click_preview_pin_split_unsplit_and_unpin() {
    let e = E2e::new("tui-preview");
    let (g, s) = e.group_new("pv", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);
    let a = e.spawn(Some(st), &["-t", "alpha", "--", "/bin/sh", "-c", "echo PREVIEW_ALPHA; exec /bin/sh"]).id;
    let b = e.spawn(Some(st), &["-t", "bravo", "--", "/bin/sh", "-c", "echo PREVIEW_BRAVO; exec /bin/sh"]).id;

    block_on(async {
        let mut t = attach(&e).await;
        // Clicking an unpinned card opens it in the single temporary preview pane.
        click_text(&mut t, &format!("{} · alpha", sid(&a))).await;
        see(&mut t, &format!("🔍 Preview {} · alpha", sid(&a))).await;
        see(&mut t, "PREVIEW_ALPHA").await;
        assert_eq!(e.group(&g).preview_task_id.as_deref(), Some(a.as_str()));
        click_text(&mut t, &format!("{} · bravo", sid(&b))).await;
        see(&mut t, &format!("🔍 Preview {} · bravo", sid(&b))).await;
        assert!(!t.contains("🔍 Preview t2"), "preview pane is reused, not stacked");
        assert_eq!(t.hit_map().panes.iter().filter(|p| p.is_preview).count(), 1);

        // [Pin] on the preview header promotes it to a permanent column.
        let pin = t.hit_map().panes.iter().find(|p| p.is_preview).and_then(|p| p.pin_btn_rect).expect("preview [Pin]");
        t.click(pin.x + 1, pin.y).await.unwrap();
        see(&mut t, &format!("📌 {} · bravo", sid(&b))).await;
        assert_eq!(columns(&e, &g), vec![vec![s.clone()], vec![b.clone()]]);
        assert!(e.group(&g).preview_task_id.is_none());

        // Keyboard: select alpha, `p` pins it; clicking a pinned card focuses its pane.
        click_text(&mut t, &format!("{} · alpha", sid(&a))).await;
        prefixed(&mut t, 'p').await;
        until(&mut t, "alpha pinned", |_| e.task(&a).pinned).await;
        click_text(&mut t, &format!("{} · bravo", sid(&b))).await;
        assert_eq!(t.focused_pane(), Some(b.as_str()));

        // `s`: split the selected card (alpha) into the focused column (bravo's).
        click_text(&mut t, &format!("{} · alpha", sid(&a))).await;
        t.key(KeyCode::Char('}')).await.unwrap(); // move focus to a pane in another column
        while t.focused_pane() != Some(b.as_str()) {
            t.key(KeyCode::Char('}')).await.unwrap();
        }
        prefixed(&mut t, 's').await;
        until(&mut t, "vertical split", |_| columns(&e, &g).iter().any(|c| c.len() == 2)).await;
        see(&mut t, "[1/2]").await;
        see(&mut t, "[2/2]").await;

        // `u`: unsplit the focused pane back into its own column.
        let split_col = columns(&e, &g).into_iter().find(|c| c.len() == 2).unwrap();
        while t.focused_pane() != Some(split_col[1].as_str()) {
            t.key(KeyCode::Char('}')).await.unwrap();
        }
        prefixed(&mut t, 'u').await;
        until(&mut t, "unsplit", |_| columns(&e, &g).iter().all(|c| c.len() == 1)).await;
        assert_eq!(columns(&e, &g).len(), 3);

        // `p` on a pinned card unpins it.
        click_text(&mut t, &format!("{} · alpha", sid(&a))).await;
        prefixed(&mut t, 'p').await;
        until(&mut t, "alpha unpinned", |_| !e.task(&a).pinned).await;
        assert_eq!(columns(&e, &g).len(), 2);
    });
}

pub fn terminal_focus_passes_keystrokes_and_modified_enter_to_agents() {
    let e = E2e::new("tui-focus");
    let (g, s) = e.group_new("focus", None, &["/bin/sh"]);
    let codex = e.spawn(Some(as_task(&g, &s, None)), &["-t", "codex", "--agent", "codex", "--pin"]).id;
    e.wait_log(&codex, "[fake:codex] READY");

    block_on(async {
        let mut t = attach(&e).await;
        click_text(&mut t, &format!("{} · codex", sid(&codex))).await;
        assert_eq!(t.focused_pane(), Some(codex.as_str()));
        t.key(KeyCode::Enter).await.unwrap();
        assert_eq!(t.mode(), InputMode::TerminalFocus);
        see(&mut t, " TERMINAL ").await;

        // Plain Enter is only a composer newline for codex (configured submit = ctrl-enter)…
        t.type_text("@print TYPED_IN_TUI").await.unwrap();
        t.key(KeyCode::Enter).await.unwrap();
        e.wait_log(&codex, "[fake:codex] NEWLINE");
        assert!(!e.logs(&codex).contains("\nTYPED_IN_TUI"));
        // …while Ctrl+Enter is encoded as CSI-u `\x1b[13;5u` and submits.
        t.key_mod(KeyCode::Enter, KeyModifiers::CONTROL).await.unwrap();
        e.wait_log(&codex, "\nTYPED_IN_TUI");
        see(&mut t, "TYPED_IN_TUI").await;

        // The shell steward pane gets plain keystrokes; Ctrl-\ leaves terminal focus.
        t.key_mod(KeyCode::Char('\\'), KeyModifiers::CONTROL).await.unwrap();
        assert_eq!(t.mode(), InputMode::Normal);
        click_text(&mut t, &format!("🏠 {} · Main", sid(&s))).await;
        t.key(KeyCode::Char('i')).await.unwrap();
        assert_eq!((t.mode(), t.focused_pane()), (InputMode::TerminalFocus, Some(s.as_str())));
        t.type_text("echo SHELL_$((6*7))").await.unwrap();
        t.key(KeyCode::Enter).await.unwrap();
        e.wait_log(&s, "\nSHELL_42");
        see(&mut t, "SHELL_42").await;
        t.key_mod(KeyCode::Char('g'), KeyModifiers::CONTROL).await.unwrap();
        assert_eq!(t.mode(), InputMode::Normal);
    });
}

pub fn modals_spawn_rename_settings_keybindings_and_confirm_close() {
    let e = E2e::new("tui-modals");
    let (g, s) = e.group_new("modals", None, &["/bin/sh"]);

    block_on(async {
        let mut t = attach(&e).await;

        // Bare layout keys only hint at the prefix; `Ctrl-b n` opens the New Task dialog.
        t.key(KeyCode::Char('n')).await.unwrap();
        assert!(t.modal().is_none());
        assert!(t.status_notice().is_some_and(|n| n.contains("Ctrl-b")), "{:?}", t.status_notice());
        prefixed(&mut t, 'n').await;
        assert!(matches!(t.modal(), Some(PromptModal::SpawnTask { .. })));
        see(&mut t, "Title:").await;
        let prefilled = match t.modal() {
            Some(PromptModal::SpawnTask { title, .. }) => title.chars().count(),
            _ => 0,
        };
        for _ in 0..prefilled {
            t.key(KeyCode::Backspace).await.unwrap();
        }
        t.type_text("tui spawned").await.unwrap();
        t.key(KeyCode::Tab).await.unwrap();
        t.key(KeyCode::Right).await.unwrap();
        t.key(KeyCode::Right).await.unwrap();
        see(&mut t, "Prompt:").await;
        t.key(KeyCode::Tab).await.unwrap();
        t.type_text("@print FROM_SPAWN_MODAL").await.unwrap();
        t.key(KeyCode::Enter).await.unwrap();
        assert!(t.modal().is_none());
        let spawned = e
            .group(&g)
            .tasks
            .into_iter()
            .find(|x| x.title == "tui spawned")
            .unwrap_or_else(|| panic!("not spawned from modal:\n{}\n{:#?}", t.text(), e.group(&g).tasks));
        assert_eq!(spawned.agent_id.as_deref(), Some("agy"));
        e.wait_log(&spawned.id, "\nFROM_SPAWN_MODAL");
        see(&mut t, "FROM_SPAWN_MODAL").await; // new unpinned task opens in the preview pane

        // `r` → rename the selected card.
        assert_eq!(t.selected_task(), Some(spawned.id.as_str()));
        prefixed(&mut t, 'r').await;
        see(&mut t, &format!("Rename Task ({})", sid(&spawned.id))).await;
        for _ in 0.."tui spawned".len() {
            t.key(KeyCode::Backspace).await.unwrap();
        }
        t.type_text("Renamed Via TUI").await.unwrap();
        t.key(KeyCode::Enter).await.unwrap();
        see(&mut t, &format!("{} · Renamed Via TUI", sid(&spawned.id))).await;
        assert_eq!(e.task(&spawned.id).title, "Renamed Via TUI");

        // `?` keybindings and `S` settings (idle timeout is daemon-side state).
        t.key(KeyCode::Char('?')).await.unwrap();
        // The whole shortcuts popup fits: its footer is visible, nothing is clipped.
        see(&mut t, "Esc, ? or Enter to close").await;
        assert!(matches!(t.modal(), Some(PromptModal::Keybindings)));
        t.key(KeyCode::Esc).await.unwrap();
        assert!(t.modal().is_none());
        let before = idle_ms(&e).await;
        t.key(KeyCode::Char('S')).await.unwrap();
        see(&mut t, "Activity Idle Timeout").await;
        t.key(KeyCode::Down).await.unwrap(); // row 0 is Theme, row 1 the idle timeout
        t.key(KeyCode::Right).await.unwrap();
        let after = idle_ms(&e).await;
        assert_ne!(before, after, "settings change must reach the daemon");
        t.key(KeyCode::Esc).await.unwrap();

        // `x` → confirm dialog; `n` cancels, `y` closes.
        prefixed(&mut t, 'x').await;
        see(&mut t, "Confirm Close Task").await;
        prefixed(&mut t, 'n').await;
        assert!(e.group(&g).tasks.iter().any(|x| x.id == spawned.id));
        prefixed(&mut t, 'x').await;
        t.key(KeyCode::Char('y')).await.unwrap();
        until(&mut t, "task closed", |t| !t.contains("Renamed Via TUI")).await;
        assert!(e.group(&g).tasks.iter().all(|x| x.id != spawned.id));

        // Closing the steward asks to close the whole group.
        click_text(&mut t, &format!("🏠 {} · Main", sid(&s))).await;
        prefixed(&mut t, 'x').await;
        see(&mut t, "Confirm Close WorkGroup").await;
        t.key(KeyCode::Esc).await.unwrap();

        // `G` rename group, `g` new group, Tab / digits switch tabs.
        prefixed(&mut t, 'G').await;
        for _ in 0.."modals".len() {
            t.key(KeyCode::Backspace).await.unwrap();
        }
        t.type_text("main").await.unwrap();
        t.key(KeyCode::Enter).await.unwrap();
        see(&mut t, "1:main").await;
        prefixed(&mut t, 'g').await;
        assert!(matches!(t.modal(), Some(PromptModal::NewGroup { .. })), "{}", t.text());
        t.key(KeyCode::Enter).await.unwrap();
        see(&mut t, "2:group-2").await;
        assert_eq!(t.active_group_idx(), 1);
        t.key(KeyCode::Tab).await.unwrap();
        assert_eq!(t.active_group_idx(), 0);
        t.key(KeyCode::Char('2')).await.unwrap();
        assert_eq!(t.active_group_idx(), 1);
        assert_eq!(e.state().len(), 2);
    });
}

async fn idle_ms(e: &E2e) -> u64 {
    let mut c = UdsClient::connect(&e.sock).await.unwrap();
    match c.request(&RpcRequest::GetSettings).await.unwrap() {
        RpcResponse::Settings { settings } => settings.idle_threshold_ms,
        other => panic!("{other:?}"),
    }
}

pub fn right_click_menus_quick_spawn_split_and_close() {
    let e = E2e::new("tui-menus");
    let (g, s) = e.group_new("menus", None, &["/bin/sh"]);

    block_on(async {
        let mut t = attach(&e).await;
        // Tab menu.
        let (x, y) = t.find("1:menus").unwrap();
        t.right_click(x, y).await.unwrap();
        assert_eq!(menu_labels(&t), vec!["New Task…", "Rename…", "Close Group"]);
        t.key(KeyCode::Esc).await.unwrap();
        assert!(t.context_menu().is_none());

        // `＋ New Task` card menu → one-click Codex.
        let add = t.hit_map().add_task_card_rect.expect("+ card");
        t.right_click(add.x + 2, add.y + 1).await.unwrap();
        assert_eq!(menu_labels(&t), vec!["Claude", "Codex", "Antigravity", "OpenCode", "Shell", "Custom…"]);
        choose(&mut t, "Codex").await;
        let codex = e.group(&g).tasks.into_iter().find(|x| x.agent_id.as_deref() == Some("codex")).expect("quick codex");
        see(&mut t, &format!("[fake:codex] READY task={}", codex.id)).await;

        // TUI-created tasks are pinned by default ("Pin New Tasks by Default" = on).
        assert!(e.task(&codex.id).pinned);
        // Card menu → Unpin, then Pin again.
        let (x, y) = t.find(&format!("{} · ", sid(&codex.id))).unwrap();
        t.right_click(x, y).await.unwrap();
        assert_eq!(menu_labels(&t), vec!["Unpin", "Rename…", "Close"]);
        choose(&mut t, "Unpin").await;
        until(&mut t, "codex unpinned", |_| !e.task(&codex.id).pinned).await;
        let (x, y) = t.find(&format!("{} · ", sid(&codex.id))).unwrap();
        t.right_click(x, y).await.unwrap();
        assert_eq!(menu_labels(&t), vec!["Pin", "Rename…", "Close"]);
        choose(&mut t, "Pin").await;
        until(&mut t, "codex pinned", |_| e.task(&codex.id).pinned).await;

        // Pane menu → Split Down creates a new task stacked in that column.
        let pane = t.hit_map().panes.iter().find(|p| p.task_id == codex.id).cloned().unwrap();
        t.right_click(pane.inner_rect.x + 2, pane.inner_rect.y + 1).await.unwrap();
        let labels = menu_labels(&t);
        assert!(labels.contains(&"Split Right".to_string()) && labels.contains(&"Split Down".to_string()), "{labels:?}");
        let before = e.group(&g).tasks.len();
        choose(&mut t, "Split Down").await;
        until(&mut t, "split-down task", |_| e.group(&g).tasks.len() == before + 1).await;
        // Split Down may open a picker or spawn directly; either way the column becomes a split.
        if t.context_menu().is_some() {
            choose(&mut t, "Shell").await;
        }
        if t.modal().is_some() {
            t.key(KeyCode::Enter).await.unwrap();
        }
        until(&mut t, "codex column split", |_| columns(&e, &g).iter().any(|c| c.len() == 2 && c.contains(&codex.id))).await;
        see(&mut t, "[2/2]").await;

        // Card menu → Close → mouse click on [ Confirm ].
        let (x, y) = t.find(&format!("{} · ", sid(&codex.id))).unwrap();
        t.right_click(x, y).await.unwrap();
        choose(&mut t, "Close").await;
        see(&mut t, "Confirm Close Task").await;
        let btn = t.hit_map().modal_confirm_btn_rect.expect("confirm button");
        t.click(btn.x + 1, btn.y).await.unwrap();
        until(&mut t, "codex closed", |_| e.group(&g).tasks.iter().all(|x| x.id != codex.id)).await;
        assert!(e.group(&g).tasks.iter().any(|x| x.id == s));
    });
}

pub fn drag_reorders_cards_splits_panes_and_resizes_columns() {
    let e = E2e::new("tui-drag");
    let (g, s) = e.group_new("drag", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);
    let a = e.spawn(Some(st), &["-t", "a", "--pin", "--", "/bin/sh"]).id;
    let b = e.spawn(Some(st), &["-t", "b", "--pin", "--", "/bin/sh"]).id;

    block_on(async {
        let mut t = attach(&e).await;
        // Only a card's title is a drag handle: dragging from its body does not reorder.
        let card_b = t.hit_map().cards.iter().find(|c| c.task_id == b).cloned().unwrap();
        let cs = t.hit_map().cards.iter().find(|c| c.task_id == s).unwrap().rect;
        let cb = card_b.rect;
        // A plain shell task has no agent: its status row (3rd inside the box) shows only the
        // status tag, with no dangling ` · ` separator.
        let status_row = &t.lines()[(cb.y + 3) as usize];
        let status_cell: String = status_row.chars().skip(cb.x as usize).take(cb.width as usize).collect();
        assert!(status_cell.contains("● IDLE") || status_cell.contains("▶ RUN"), "{status_cell:?}");
        assert!(!status_cell.contains(" · "), "{status_cell:?}");
        let before = e.group(&g).card_grid.rows.concat();
        t.drag((cb.x + cb.width / 2, cb.y + 3), (cs.x + 1, cs.y + 1)).await.unwrap();
        t.tick().await.unwrap();
        assert_eq!(e.group(&g).card_grid.rows.concat(), before, "body drag must not reorder");
        // Drag card b by its title onto the steward card → b moves ahead of a.
        let title = card_b.title_rect.expect("card title handle");
        t.drag((title.x + 1, title.y), (cs.x + 1, cs.y + 1)).await.unwrap();
        until(&mut t, "card order changed", |_| {
            let o = e.group(&g).card_grid.rows.concat();
            o.iter().position(|x| x == &b) < o.iter().position(|x| x == &a)
        })
        .await;

        // Drag b's pane header onto the lower half of a's pane → vertical split.
        let pa = t.hit_map().panes.iter().find(|p| p.task_id == a).cloned().unwrap();
        let pb = t.hit_map().panes.iter().find(|p| p.task_id == b).cloned().unwrap();
        let target = (pa.outer_rect.x + pa.outer_rect.width / 2, pa.outer_rect.y + pa.outer_rect.height * 3 / 4);
        t.drag((pb.header_rect.x + 4, pb.header_rect.y), target).await.unwrap();
        until(&mut t, "b stacked under a", |_| columns(&e, &g).iter().any(|c| c == &vec![a.clone(), b.clone()])).await;

        // Drag the junction between the two remaining columns *on the title row* → it only
        // resizes (no pane move), column weights change.
        let h = t
            .hit_map()
            .resize_handles
            .iter()
            .find(|h| matches!(h.kind, agstew_tui::render::ResizeKind::Columns { .. }))
            .cloned()
            .expect("column resize handle");
        let layout_before = columns(&e, &g);
        let (hx, hy) = (h.rect.x + h.rect.width / 2, h.rect.y);
        t.drag((hx, hy), (hx + 20, hy)).await.unwrap();
        until(&mut t, "column weights changed", |_| {
            let cols = e.group(&g).session_columns;
            cols.len() == 2 && cols[0].weight != cols[1].weight
        })
        .await;
        let cols = e.group(&g).session_columns;
        assert!(cols[0].weight > cols[1].weight, "dragging right widens the left column");
        assert_eq!(columns(&e, &g), layout_before, "a junction drag must not move panes");
    });
}

pub fn detach_and_reattach_restore_the_same_workspace() {
    let e = E2e::new("tui-detach");

    e.ok(&["daemon", "start"]); // `agstew tui` runs ensure_daemon before attaching
    block_on(async {
        // Attaching to an empty daemon bootstraps a default group named after the directory.
        let mut t = attach(&e).await;
        see(&mut t, "1:project").await;
        let g = e.state()[0].id.clone();
        let s = e.state()[0].steward_id.clone();
        let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "survivor", "--agent", "claude"]).id;
        see(&mut t, &format!("{} · survivor", sid(&w))).await;
        click_text(&mut t, &format!("{} · survivor", sid(&w))).await; // preview it
        see(&mut t, "[fake:claude] READY").await;

        // Bare `q` no longer detaches; Ctrl-b q does.
        t.key(KeyCode::Char('q')).await.unwrap();
        assert!(!t.should_quit());
        t.key_mod(KeyCode::Char('b'), KeyModifiers::CONTROL).await.unwrap();
        t.key(KeyCode::Char('q')).await.unwrap();
        assert!(t.should_quit());
        drop(t);

        // Sessions keep running while no client is attached.
        e.send(&w, "@print WHILE_DETACHED");
        e.wait_log(&w, "\nWHILE_DETACHED");

        let mut t2 = attach(&e).await;
        see(&mut t2, &format!("🔍 Preview {} · survivor", sid(&w))).await; // preview is daemon-side state
        see(&mut t2, "WHILE_DETACHED").await;
        assert_eq!(e.state().len(), 1, "re-attach must not create another group");
        // The ⎋ button detaches too.
        let d = t2.hit_map().detach_btn_rect.expect("detach button");
        t2.click(d.x + 1, d.y).await.unwrap();
        assert!(t2.should_quit());
    });
}

/// Every PTY of `t`'s panes has `t`'s pane size (as the daemon last reported it).
fn ptys_fit(t: &HeadlessTui) -> bool {
    t.hit_map().panes.iter().all(|p| {
        t.screen(&p.task_id).is_some_and(|scr| (scr.rows, scr.cols) == (p.inner_rect.height, p.inner_rect.width))
    })
}

/// Two TUIs on one daemon (a narrow and a wide terminal window): opening the preview (daemon-side
/// state) re-lays out both and each resizes the shared PTYs to its own panes. The wide one going
/// last left Main wider than the narrow TUI's pane, and the narrow one never took it back (it
/// only resized a pane whose own size changed), so long lines ran past its pane borders until
/// its window was resized. Now the TUI the user acts in takes the PTYs back, and an idle one
/// does not fight for them.
pub fn two_tuis_of_different_widths_share_ptys_and_the_one_in_use_sizes_them() {
    let e = E2e::new("tui-two-widths");
    let (g, s) = e.group_new("tw", None, &["/bin/sh"]);
    let a = e.spawn(Some(as_task(&g, &s, None)), &["-t", "alpha", "--", "/bin/sh", "-c", "echo TW_ALPHA; exec /bin/sh"]).id;

    block_on(async {
        let mut narrow = attach(&e).await;
        see(&mut narrow, &format!("🏠 {} · Main", sid(&s))).await;
        until(&mut narrow, "PTYs fit the narrow TUI", ptys_fit).await;

        // The preview opens in the narrow TUI; the wide one (another window) follows it.
        click_text(&mut narrow, &format!("{} · alpha", sid(&a))).await;
        see(&mut narrow, &format!("🔍 Preview {} · alpha", sid(&a))).await;
        until(&mut narrow, "PTYs fit the narrow TUI with the preview", ptys_fit).await;
        let narrow_main = narrow.hit_map().panes.iter().find(|p| p.task_id == s).expect("Main pane").inner_rect;

        let mut wide = HeadlessTui::attach(&e.sock, &e.project.display().to_string(), 268, 60).await.unwrap();
        wide.disable_auto_copy();
        see(&mut wide, &format!("🔍 Preview {} · alpha", sid(&a))).await;
        until(&mut wide, "PTYs fit the wide TUI", ptys_fit).await;
        let wide_main = wide.hit_map().panes.iter().find(|p| p.task_id == s).expect("Main pane").inner_rect;
        assert!(wide_main.width > narrow_main.width, "{wide_main:?} vs {narrow_main:?}");

        // The narrow TUI left idle does not fight back: the PTYs keep the wide TUI's sizes.
        narrow.tick().await.unwrap();
        narrow.tick().await.unwrap();
        assert_eq!(narrow.screen(&s).map(|scr| scr.cols), Some(wide_main.width));

        // The user moves the pointer in the narrow TUI: its panes size the PTYs again.
        narrow.mouse(MouseEventKind::Moved, 0, H - 1, KeyModifiers::NONE).await.unwrap();
        until(&mut narrow, "PTYs fit the narrow TUI again after input", ptys_fit).await;
        assert_eq!(narrow.screen(&s).map(|scr| scr.cols), Some(narrow_main.width));

        // And the wide TUI, idle, leaves them so.
        wide.tick().await.unwrap();
        narrow.tick().await.unwrap();
        assert!(ptys_fit(&narrow), "an idle TUI must not take the PTYs back");
    });
}

pub fn window_resize_scrollback_and_alternate_screen_apps() {
    let e = E2e::new("tui-resize");
    let (g, s) = e.group_new("rs", None, &["/bin/sh"]);
    let claude = e.spawn(Some(as_task(&g, &s, None)), &["-t", "tuiapp", "--agent", "claude", "--pin"]).id;
    e.wait_log(&claude, "[fake:claude] READY");

    block_on(async {
        let mut t = HeadlessTui::attach(&e.sock, &e.project.display().to_string(), 24, 6).await.unwrap();
        assert!(t.contains("Window too small"), "{}", t.text());
        t.resize(120, 40).await.unwrap();
        see(&mut t, &format!("🏠 {} · Main", sid(&s))).await;
        until(&mut t, "PTYs follow the new pane sizes", |t| {
            t.hit_map().panes.iter().all(|p| {
                t.screen(&p.task_id).is_some_and(|scr| (scr.rows, scr.cols) == (p.inner_rect.height, p.inner_rect.width))
            })
        })
        .await;

        // Scrollback: PgUp shows the history marker, End snaps back to live.
        e.send(&s, "for i in $(seq 1 120); do echo SCROLL_$i; done");
        e.wait_log(&s, "SCROLL_120");
        click_text(&mut t, &format!("🏠 {} · Main", sid(&s))).await;
        t.key(KeyCode::PageUp).await.unwrap();
        see(&mut t, "[↑12]").await;
        assert_eq!(t.screen(&s).unwrap().scrollback_offset, 12);
        // Further back than one screen (the offset once overflowed in vt100 past the screen's
        // height: a debug daemon panicked), then past the end of the scrollback: its oldest
        // screen, and no further.
        let rows = t.screen(&s).unwrap().rows as usize;
        let back = 12 * (rows / 12 + 2);
        for _ in 0..back / 12 - 1 {
            t.key(KeyCode::PageUp).await.unwrap();
        }
        see(&mut t, &format!("[↑{back}]")).await;
        let scr = t.screen(&s).unwrap();
        assert!(back > rows && scr.scrollback_offset == back && scr.lines.len() == rows, "{back} > {rows}");
        // The bottom rows show the lines `back` lines above the live screen's bottom rows.
        see(&mut t, &format!("SCROLL_{} ", 120 - back)).await;
        assert!(!t.contains(&format!("SCROLL_{} ", 120 - back + 2)), "{}", t.text());
        for _ in 0..60 {
            t.key(KeyCode::PageUp).await.unwrap();
        }
        let end = t.screen(&s).unwrap().scrollback_offset;
        assert!(end > back && end < back + 60 * 12, "clamped to the scrollback: {end}");
        see(&mut t, &format!("[↑{end}]")).await;
        t.key(KeyCode::PageUp).await.unwrap();
        assert_eq!(t.screen(&s).unwrap().scrollback_offset, end, "no further than the oldest line");
        t.key(KeyCode::PageDown).await.unwrap();
        until(&mut t, "one page down from the end", |t| t.screen(&s).is_some_and(|x| x.scrollback_offset == end - 12)).await;
        t.key(KeyCode::End).await.unwrap();
        until(&mut t, "back to live", |t| t.screen(&s).is_some_and(|x| x.scrollback_offset == 0)).await;
        assert!(!t.contains("[↑"));

        // Full-screen TUI apps: alternate screen + mouse reporting are tracked per pane.
        e.send(&claude, "@altscreen ALT_SCREEN_APP_VIEW");
        until(&mut t, "alternate screen", |t| t.screen(&claude).is_some_and(|x| x.alternate_screen && x.mouse_protocol)).await;
        see(&mut t, ">> ALT_SCREEN_APP_VIEW").await;
        e.send(&claude, "@mainscreen");
        until(&mut t, "main screen", |t| t.screen(&claude).is_some_and(|x| !x.alternate_screen)).await;
        assert!(!t.contains(">> ALT_SCREEN_APP_VIEW"), "main screen restored:\n{}", t.text());
        assert_ne!(e.task(&claude).status, TaskStatus::Exited, "the TUI app survives screen switches");
    });
}

async fn settings(e: &E2e) -> agstew_proto::DaemonSettings {
    let mut c = UdsClient::connect(&e.sock).await.unwrap();
    match c.request(&RpcRequest::GetSettings).await.unwrap() {
        RpcResponse::Settings { settings } => settings,
        other => panic!("{other:?}"),
    }
}

pub fn pages_pane_buttons_theme_and_worktree_checkbox() {
    let e = E2e::builder("tui-pages").git_repo().build();
    let (g, s) = e.group_new("pages", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);
    let a = e.spawn(Some(st), &["-t", "alpha", "--pin", "--", "/bin/sh"]).id;
    let b = e.spawn(Some(st), &["-t", "bravo", "--pin", "--", "/bin/sh"]).id;
    e.ok(&["layout", "move-session", "-g", &g, &b, "--page", "1", "--col", "0"]);

    block_on(async {
        let mut t = attach(&e).await;
        // Two session pages: only page 0 is rendered; `]` / `[` switch pages.
        until(&mut t, "page tabs", |t| t.hit_map().session_page_count == 2).await;
        assert_eq!(t.hit_map().session_active_page, 0);
        assert!(t.contains(&format!("📌 {} · alpha", sid(&a))) && !t.contains(&format!("📌 {} · bravo", sid(&b))), "{}", t.text());
        t.key(KeyCode::Char(']')).await.unwrap();
        see(&mut t, &format!("📌 {} · bravo", sid(&b))).await;
        assert_eq!(t.hit_map().session_active_page, 1);
        assert!(!t.contains(&format!("📌 {} · alpha", sid(&a))));
        t.key(KeyCode::Char('[')).await.unwrap();
        see(&mut t, &format!("📌 {} · alpha", sid(&a))).await;

        // Pinned panes carry Unpin + ✕ header buttons.
        let pane = t.hit_map().panes.iter().find(|p| p.task_id == a).cloned().unwrap();
        let unpin = pane.pin_btn_rect.expect("Unpin button on pinned pane");
        t.click(unpin.x + 1, unpin.y).await.unwrap();
        until(&mut t, "alpha unpinned", |_| !e.task(&a).pinned).await;
        // Preview it again, pin it back through the preview header, then close it with ✕.
        click_text(&mut t, &format!("{} · alpha", sid(&a))).await;
        see(&mut t, &format!("🔍 Preview {} · alpha", sid(&a))).await;
        let pin = t.hit_map().panes.iter().find(|p| p.is_preview).and_then(|p| p.pin_btn_rect).unwrap();
        t.click(pin.x + 1, pin.y).await.unwrap();
        until(&mut t, "alpha pinned again", |_| e.task(&a).pinned).await;
        let close = t.hit_map().panes.iter().find(|p| p.task_id == a).and_then(|p| p.close_btn_rect).expect("✕");
        t.click(close.x + 1, close.y).await.unwrap();
        see(&mut t, "Confirm Close Task").await;
        t.key(KeyCode::Char('y')).await.unwrap();
        until(&mut t, "alpha closed", |_| e.group(&g).tasks.iter().all(|x| x.id != a)).await;

        // Theme (Settings row 0) is daemon-side and shared by all clients.
        let before = settings(&e).await.theme;
        t.key(KeyCode::Char('S')).await.unwrap();
        see(&mut t, "Theme").await;
        t.key(KeyCode::Right).await.unwrap();
        t.key(KeyCode::Esc).await.unwrap();
        let after = settings(&e).await.theme;
        assert_ne!(before, after, "theme change must reach the daemon");
        let t2 = attach(&e).await;
        drop(t2); // a second client attaches fine with the new theme

        // "Pin New Tasks by Default" (row 4) off → a quick-spawned task opens in the preview pane.
        assert!(settings(&e).await.pin_new_tasks);
        t.key(KeyCode::Char('S')).await.unwrap();
        see(&mut t, "Pin New Tasks by Default").await;
        for _ in 0..4 {
            t.key(KeyCode::Down).await.unwrap();
        }
        t.key(KeyCode::Right).await.unwrap();
        t.key(KeyCode::Esc).await.unwrap();
        assert!(!settings(&e).await.pin_new_tasks, "setting reaches the daemon");
        let add = t.hit_map().add_task_card_rect.expect("+ card");
        t.right_click(add.x + 2, add.y + 1).await.unwrap();
        choose(&mut t, "Shell").await;
        let quick = e.group(&g).tasks.into_iter().last().unwrap();
        assert!(!quick.pinned, "unpinned when the setting is off");
        see(&mut t, &format!("🔍 Preview {}", sid(&quick.id))).await;

        // New Task dialog: the Git Worktree checkbox prefills a name from the title.
        prefixed(&mut t, 'n').await;
        let prefilled = match t.modal() {
            Some(PromptModal::SpawnTask { title, .. }) => title.chars().count(),
            _ => panic!("spawn dialog not open"),
        };
        for _ in 0..prefilled {
            t.key(KeyCode::Backspace).await.unwrap();
        }
        t.type_text("wt task").await.unwrap();
        for _ in 0..3 {
            t.key(KeyCode::Tab).await.unwrap(); // title → agent → command → worktree checkbox
        }
        t.key(KeyCode::Char(' ')).await.unwrap();
        assert!(matches!(t.modal(), Some(PromptModal::SpawnTask { use_worktree: true, .. })), "{}", t.text());
        t.key(KeyCode::Enter).await.unwrap();
        let wt = e
            .group(&g)
            .tasks
            .into_iter()
            .find(|x| x.title == "wt task")
            .unwrap_or_else(|| panic!("not spawned:\n{}", t.text()));
        let name = wt.worktree_name.clone().expect("worktree created from the checkbox");
        assert!(wt.cwd.contains(".agstew/worktrees/"), "{}", wt.cwd);
        see(&mut t, &format!("⎇ {name}")).await;
    });
}

fn worktree_close(t: &HeadlessTui) -> agstew_tui::render::WorktreeClose {
    match t.modal() {
        Some(PromptModal::ConfirmClose {
            target: agstew_tui::render::ConfirmCloseTarget::Task { worktree: Some(wt), .. },
            ..
        }) => wt.clone(),
        other => panic!("expected a worktree close dialog, got {other:?}\n{}", t.text()),
    }
}

/// Closing a task that owns a worktree: a clean one is removed by default, one with unsaved work
/// is kept unless the user explicitly ticks removal (`r` or a click on the checkbox).
pub fn close_dialog_offers_worktree_removal_based_on_its_state() {
    let e = E2e::builder("tui-wt-close").git_repo().build();
    let (g, s) = e.group_new("wt", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);
    let clean = e.spawn(Some(st), &["-t", "clean", "--worktree", "clean-wt", "--", "/bin/sh"]);
    let dirty = e.spawn(Some(st), &["-t", "dirty", "--worktree", "dirty-wt", "--", "/bin/sh"]);
    let clean_dir = std::path::PathBuf::from(clean.worktree_path.clone().unwrap());
    let dirty_dir = std::path::PathBuf::from(dirty.worktree_path.clone().unwrap());
    std::fs::write(dirty_dir.join("unsaved.txt"), "work in progress\n").unwrap();

    block_on(async {
        let mut t = attach(&e).await;
        // Clean worktree: removal pre-selected; confirming deletes the checkout.
        click_text(&mut t, &format!("{} · clean", sid(&clean.id))).await;
        prefixed(&mut t, 'x').await;
        see(&mut t, "Worktree 'clean-wt' has no changes").await;
        let wt = worktree_close(&t);
        assert!(wt.work.is_none() && !wt.shared && wt.remove, "{wt:?}");
        t.key(KeyCode::Char('y')).await.unwrap();
        until(&mut t, "clean task closed", |_| e.group(&g).tasks.iter().all(|x| x.id != clean.id)).await;
        assert!(!clean_dir.exists(), "clean worktree removed");

        // Dirty worktree: kept by default; `r` toggles removal on and off.
        click_text(&mut t, &format!("{} · dirty", sid(&dirty.id))).await;
        prefixed(&mut t, 'x').await;
        see(&mut t, "Also remove worktree").await;
        let wt = worktree_close(&t);
        assert!(wt.work.is_some() && !wt.remove, "unsaved work is detected: {wt:?}");
        t.key(KeyCode::Char('r')).await.unwrap();
        assert!(worktree_close(&t).remove);
        let toggle = t.hit_map().modal_toggle_rect.expect("checkbox row");
        t.click(toggle.x + 1, toggle.y).await.unwrap();
        assert!(!worktree_close(&t).remove, "clicking the checkbox toggles it back");
        t.key(KeyCode::Char('y')).await.unwrap();
        until(&mut t, "dirty task closed", |_| e.group(&g).tasks.iter().all(|x| x.id != dirty.id)).await;
        assert!(dirty_dir.join("unsaved.txt").exists(), "work must be kept");
    });
}

/// Rename / new-task text fields have a real cursor: ←/→, Home/End, Backspace/Delete and typing
/// all act at the cursor position (bug 44).
pub fn text_fields_edit_at_the_cursor() {
    let e = E2e::new("tui-textfield");
    let (_g, s) = e.group_new("txt", None, &["/bin/sh"]);
    block_on(async {
        let mut t = attach(&e).await;
        let title = t
            .hit_map()
            .cards
            .iter()
            .find(|c| c.task_id == s)
            .and_then(|c| c.title_rect)
            .unwrap();
        t.click(title.x + 1, title.y).await.unwrap();
        // Ctrl-b r → rename "Main".
        t.key_mod(KeyCode::Char('b'), KeyModifiers::CONTROL).await.unwrap();
        t.key(KeyCode::Char('r')).await.unwrap();
        assert!(matches!(t.modal(), Some(PromptModal::RenameTask { .. })), "{}", t.text());
        t.key(KeyCode::Left).await.unwrap();
        t.key(KeyCode::Left).await.unwrap();
        t.type_text("X").await.unwrap(); // Ma|in → MaX|in
        t.key(KeyCode::Home).await.unwrap();
        t.key(KeyCode::Delete).await.unwrap(); // |MaXin → |aXin
        t.key(KeyCode::End).await.unwrap();
        t.type_text("!").await.unwrap(); // aXin!
        match t.modal() {
            Some(PromptModal::RenameTask { buffer, .. }) => assert_eq!(buffer.as_str(), "aXin!"),
            other => panic!("rename modal expected, got {other:?}"),
        }
        t.key(KeyCode::Enter).await.unwrap();
        e.wait_task(&s, "renamed with cursor edits", |task| task.title == "aXin!");

        // Ctrl-b c → new task panel: the title field edits at the cursor too.
        t.key_mod(KeyCode::Char('b'), KeyModifiers::CONTROL).await.unwrap();
        t.key(KeyCode::Char('c')).await.unwrap();
        for _ in 0..3 {
            t.key(KeyCode::Left).await.unwrap();
        }
        t.type_text("_").await.unwrap(); // wor_|ker
        let title_of = |t: &HeadlessTui| match t.modal() {
            Some(PromptModal::SpawnTask { title, .. }) => title.as_str().to_string(),
            other => panic!("spawn modal expected, got {other:?}"),
        };
        assert_eq!(title_of(&t), "wor_ker");
        t.key(KeyCode::Backspace).await.unwrap();
        t.key(KeyCode::Right).await.unwrap();
        t.type_text("-").await.unwrap(); // work-|er
        assert_eq!(title_of(&t), "work-er");
        t.key(KeyCode::Esc).await.unwrap();
        assert!(t.modal().is_none());
    });
}

/// The Main (steward) pane and card borders use their own accent (the theme accent's complement),
/// distinct from worker panes (bug 52).
pub fn main_window_border_has_its_own_accent() {
    let e = E2e::new("tui-steward-accent");
    let (g, s) = e.group_new("accent", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "w", "--pin", "--", "/bin/sh"]).id;
    block_on(async {
        let mut t = attach(&e).await;
        until(&mut t, "both panes", |t| t.hit_map().panes.len() >= 2).await;
        // Select the worker so the Main card shows its own (unselected) border.
        let wt = t.hit_map().cards.iter().find(|c| c.task_id == w).and_then(|c| c.title_rect).unwrap();
        t.click(wt.x + 1, wt.y).await.unwrap();
        let border_fg = |t: &HeadlessTui, tid: &str| {
            let p = t.hit_map().panes.iter().find(|p| p.task_id == tid).unwrap().outer_rect;
            t.fg_at(p.x, p.y + 2)
        };
        let card_fg = |t: &HeadlessTui, tid: &str| {
            let c = t.hit_map().cards.iter().find(|c| c.task_id == tid).unwrap().rect;
            t.fg_at(c.x, c.y + 1)
        };
        let (main_pane, worker_pane) = (border_fg(&t, &s), border_fg(&t, &w));
        assert_eq!(main_pane, card_fg(&t, &s), "Main pane and card share the steward accent");
        assert_ne!(main_pane, worker_pane, "Main border must differ from worker borders");
        assert_ne!(main_pane, card_fg(&t, &w));
    });
}

fn notif_panel(t: &HeadlessTui) -> agstew_tui::render::NotifPanel {
    match t.modal() {
        Some(PromptModal::Notifications(p)) => p.clone(),
        other => panic!("notification center not open: {other:?}\n{}", t.text()),
    }
}

/// Tabs show `●` for open infos and `!N` for N open decisions (only `!N` when both), the top
/// bar `🔔 N`, cards `●` / `!`. Viewing a group clears nothing. The notification center (`m`,
/// or a click on 🔔): decisions first, selecting an info handles it (it stays listed and `u`
/// undoes it), Space handles the selection, `a` every info, Tab shows the Handled page (who,
/// why, `u` reopens), Enter goes to the task. Mouse: tabs, rows, wheel, click outside closes.
pub fn notification_center_badges_and_panel() {
    let e = E2e::new("tui-notify");
    let (ga, sa) = e.group_new("alpha", None, &["/bin/sh"]);
    let (gb, sb) = e.group_new("beta", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&gb, &sb, None)), &["-t", "bw", "--", "/bin/sh"]);
    let dot = format!(" 2:beta{} ", agstew_tui::render::TAB_UNSEEN_DOT);

    block_on(async {
        let mut t = attach(&e).await;
        see(&mut t, " 🔔 ").await;
        assert!(!t.contains("🔔 1") && !t.contains(&dot) && !t.contains("!1"), "{}", t.text());

        // A done report reaching beta's Main: ● on beta, 🔔 1; viewing beta keeps it.
        e.ok_as(Some(as_task(&gb, &w.id, Some(&sb))), &["report", "-s", "done", "beta finished\nall green"]);
        see(&mut t, &dot).await;
        see(&mut t, " 🔔 1 ").await;
        let (x, y) = t.find(&dot).unwrap();
        assert_eq!(format!("{:?}", t.fg_at(x + 7, y)), "LightRed", "{}", t.text());
        t.key(KeyCode::Char('2')).await.unwrap();
        until(&mut t, "beta active", |t| t.active_group_idx() == 1).await;
        for _ in 0..5 {
            t.tick().await.unwrap();
        }
        assert!(t.contains(&dot) && t.contains(&format!("● {} · bw", sid(&w.id))), "{}", t.text());

        // A decision from Main: `!1` replaces the dot; 🔔 counts both; Main's card shows `!`.
        e.ok_as(Some(as_task(&gb, &sb, None)), &["notify", "raise", "--kind", "decision", "Deploy now?", "Staging looks fine."]);
        see(&mut t, " 2:beta !1 ").await;
        see(&mut t, " 🔔 2 ").await;
        assert!(!t.contains(&dot) && t.contains(&format!("! 🏠 {} · Main", sid(&sb))), "{}", t.text());

        // `m` opens and closes it; so does a click on 🔔.
        t.key(KeyCode::Char('m')).await.unwrap();
        notif_panel(&t);
        t.key(KeyCode::Char('m')).await.unwrap();
        assert!(t.modal().is_none(), "[interact/close] m closes");
        let bell = t.hit_map().bell_btn_rect.expect("[display/bell] clickable");
        t.click(bell.x + 1, bell.y).await.unwrap();
        notif_panel(&t);
        let bell = t.hit_map().bell_btn_rect.unwrap();
        t.click(bell.x + 1, bell.y).await.unwrap();
        assert!(t.modal().is_none(), "[interact/close] 🔔 toggles");
        // `m`: decisions first and selected; the decision is not handled by being shown.
        t.key(KeyCode::Char('m')).await.unwrap();
        let p = notif_panel(&t);
        assert!(!p.handled_tab);
        assert_eq!(p.items.iter().map(|n| n.kind).collect::<Vec<_>>(), vec![NotificationKind::Decision, NotificationKind::Info]);
        assert_eq!(p.selected_id, Some(p.items[0].id));
        assert!(t.contains("Open (2)") && t.contains("Staging looks fine.") && t.contains("2:beta"), "{}", t.text());
        assert_eq!(e.group(&gb).open_decisions(), 1);

        // ↓ opens the info: handled by the user, still listed; `u` undoes it.
        t.key(KeyCode::Down).await.unwrap();
        assert!(t.contains("all green"), "{}", t.text());
        assert_eq!(e.group(&gb).open_infos(), 0);
        let p = notif_panel(&t);
        assert_eq!(p.items.len(), 2, "kept listed until the page is left");
        assert_eq!(p.items[1].handled_by, Some(NotificationHandler::User));
        see(&mut t, " 2:beta !1 ").await;
        t.key(KeyCode::Char('u')).await.unwrap();
        assert_eq!(e.group(&gb).open_infos(), 1);
        // `a`: every info handled, decisions untouched.
        t.key(KeyCode::Char('a')).await.unwrap();
        assert_eq!((e.group(&gb).open_infos(), e.group(&gb).open_decisions()), (0, 1));
        // Space on the decision.
        t.key(KeyCode::Up).await.unwrap();
        t.key(KeyCode::Char(' ')).await.unwrap();
        assert_eq!(e.group(&gb).open_decisions(), 0);
        see(&mut t, " 🔔 ").await;
        assert!(!t.contains("🔔 1") && !t.contains("!1 "), "{}", t.text());

        // Tab: the Handled page, newest first, with who handled them; `u` reopens.
        t.key(KeyCode::Tab).await.unwrap();
        until(&mut t, "handled page", |t| notif_panel(t).handled_tab && notif_panel(t).items.len() == 2).await;
        assert!(t.contains("Handled by user"), "{}", t.text());
        let first = notif_panel(&t).items[0].clone();
        assert_eq!(first.kind, NotificationKind::Decision, "handled last, listed first");
        t.key(KeyCode::Char('u')).await.unwrap();
        assert_eq!(e.group(&gb).open_decisions(), 1);
        // Main handles the info with a reason: shown on the Handled page.
        let info_id = notif_panel(&t).items.iter().find(|n| n.kind == NotificationKind::Info).unwrap().id;
        e.ok(&["notify", "reopen", &info_id.to_string()]);
        e.ok(&["notify", "resolve", &info_id.to_string(), "--by", "steward", "--reason", "Merged by Main"]);
        until(&mut t, "steward reason", |t| t.contains("Merged by Main") || notif_panel(t).items.len() == 1).await;
        t.key(KeyCode::Down).await.unwrap();
        see(&mut t, "Handled by steward").await;
        see(&mut t, "Merged by Main").await;

        // Back to Open; go to alpha, then Enter on beta's decision jumps to beta's Main.
        t.key(KeyCode::Esc).await.unwrap();
        assert!(t.modal().is_none());
        t.key(KeyCode::Char('1')).await.unwrap();
        until(&mut t, "alpha active", |t| t.active_group_idx() == 0).await;
        t.key(KeyCode::F(3)).await.unwrap();
        assert_eq!(notif_panel(&t).items.len(), 1);
        t.key(KeyCode::Enter).await.unwrap();
        assert!(t.modal().is_none());
        until(&mut t, "jumped to beta", |t| t.active_group_idx() == 1 && t.selected_task() == Some(sb.as_str())).await;
        assert_eq!(t.focused_pane(), Some(sb.as_str()), "[interact/enter] the task's pane is focused");
        assert_eq!(e.group(&gb).open_decisions(), 1, "a decision is never handled by looking at it");

        // Enter on an info in alpha: goes there and handles it.
        e.ok_as(Some(as_task(&ga, &sa, None)), &["notify", "raise", "Alpha note"]);
        see(&mut t, " 🔔 2 ").await;
        t.key(KeyCode::Char('m')).await.unwrap();
        let p = notif_panel(&t);
        assert_eq!(p.items[0].title, "Alpha note", "tab order: alpha first");
        t.key(KeyCode::Enter).await.unwrap();
        until(&mut t, "jumped to alpha", |t| t.active_group_idx() == 0 && t.modal().is_none()).await;
        assert_eq!(e.group(&ga).open_infos(), 0, "[interact/enter] an info is read by going to it");
        see(&mut t, " 🔔 1 ").await;

        // Mouse: 🔔 opens, the Handled tab, rows, the wheel, a click outside closes.
        let bell = t.hit_map().bell_btn_rect.expect("bell");
        t.click(bell.x + 1, bell.y).await.unwrap();
        notif_panel(&t);
        let (_, hr) = *t.hit_map().notif_tab_rects.iter().find(|(h, _)| *h).unwrap();
        t.click(hr.x + 1, hr.y).await.unwrap();
        until(&mut t, "handled page by click", |t| notif_panel(t).handled_tab && notif_panel(t).items.len() >= 2).await;
        let second = t.hit_map().notif_row_rects[1];
        t.click(second.1.x + 2, second.1.y).await.unwrap();
        assert_eq!(notif_panel(&t).selected_id, Some(second.0));
        let list = t.hit_map().notif_list_rect.unwrap();
        t.mouse(crossterm::event::MouseEventKind::ScrollUp, list.x + 2, list.y + 1, KeyModifiers::NONE).await.unwrap();
        assert_eq!(notif_panel(&t).selected_id, Some(t.hit_map().notif_row_rects[0].0));
        t.click(0, H - 1).await.unwrap();
        assert!(t.modal().is_none(), "{}", t.text());
    });
}

/// Display: a long body shows in full (wrapped) and scrolls (PgDn/PgUp, wheel over the text);
/// a task that was closed is reached through its group's Main; on narrow / short terminals the
/// popup stays inside the screen, down to a "too small" line.
pub fn notification_center_long_text_and_small_terminals() {
    let e = E2e::new("tui-notify-long");
    let (g, s) = e.group_new("long", None, &["/bin/sh"]);
    let body: String = (1..=80).map(|i| format!("LINE_{i:02} of the details\n")).collect::<String>()
        + &"word ".repeat(60)
        + "WRAPPED_TAIL";
    e.ok_as(Some(as_task(&g, &s, None)), &["notify", "raise", "-k", "decision", "Long one", &body]);

    block_on(async {
        let mut t = attach(&e).await;
        see(&mut t, " 🔔 1 ").await;
        t.key(KeyCode::Char('m')).await.unwrap();
        assert!(t.contains("LINE_01") && !t.contains("LINE_80"), "[display/long] top first:\n{}", t.text());
        for _ in 0..30 {
            if t.contains("WRAPPED_TAIL") {
                break;
            }
            t.key(KeyCode::PageDown).await.unwrap();
        }
        assert!(t.contains("LINE_80") || t.contains("WRAPPED_TAIL"), "[display/long] PgDn reaches the end:\n{}", t.text());
        assert!(t.contains("WRAPPED_TAIL"), "[display/long] the long line wraps, nothing cut:\n{}", t.text());
        assert!(!t.contains("LINE_01"), "[display/long] scrolled");
        while notif_panel(&t).detail_scroll > 0 {
            t.key(KeyCode::PageUp).await.unwrap();
        }
        assert!(t.contains("LINE_01"), "[display/long] PgUp back to the top");
        let d = t.hit_map().notif_detail_rect.unwrap();
        for _ in 0..5 {
            t.mouse(crossterm::event::MouseEventKind::ScrollDown, d.x + 2, d.y + 1, KeyModifiers::NONE).await.unwrap();
        }
        assert_eq!(notif_panel(&t).detail_scroll, 10, "[interact/wheel] the wheel over the text scrolls it");
        assert!(!t.contains("LINE_01"), "[interact/wheel]");

        // Narrow / short terminals: inside the screen, readable, then a "too small" line.
        for (w, h) in [(100u16, 30u16), (70, 20), (48, 14), (36, 10), (34, 9)] {
            t.resize(w, h).await.unwrap();
            t.tick().await.unwrap();
            if h >= 10 && w >= 36 {
                let p = t.hit_map().notif_popup_rect.unwrap_or_else(|| panic!("[display/small] {w}x{h}: no popup\n{}", t.text()));
                assert!(p.x + p.width <= w && p.y + p.height <= h, "[display/small] {w}x{h}: popup {p:?} overflows");
            }
            if h >= 20 {
                assert!(t.contains("Long one") && t.contains("Open (1)"), "[display/small] {w}x{h}:\n{}", t.text());
            }
        }
        assert!(t.contains("Window too small"), "[display/small] smallest:\n{}", t.text());
        t.resize(W, H).await.unwrap();
        t.key(KeyCode::Esc).await.unwrap();
    });
}

/// Consistency: two TUIs attached at once and the CLI act on the same daemon state — handled in
/// one TUI, the other updates; handled / reopened by the CLI, both update; viewing a group
/// clears nothing. Going to a notification of a closed task shows its group's Main.
pub fn notification_center_two_clients_and_cli_stay_in_sync() {
    let e = E2e::new("tui-notify-sync");
    let (_ga, _sa) = e.group_new("alpha", None, &["/bin/sh"]);
    let (gb, sb) = e.group_new("beta", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&gb, &sb, None)), &["-t", "bw", "--pin", "--", "/bin/sh"]);
    let dot = format!(" 2:beta{} ", agstew_tui::render::TAB_UNSEEN_DOT);

    block_on(async {
        let mut t1 = attach(&e).await;
        let mut t2 = attach(&e).await;
        e.ok_as(Some(as_task(&gb, &w.id, Some(&sb))), &["report", "-s", "done", "for both"]);
        for t in [&mut t1, &mut t2] {
            see(t, &dot).await;
            see(t, " 🔔 1 ").await;
        }
        // Both view beta: nothing is cleared by looking at the group.
        for t in [&mut t1, &mut t2] {
            t.key(KeyCode::Char('2')).await.unwrap();
            until(t, "beta active", |t| t.active_group_idx() == 1).await;
        }
        t1.tick().await.unwrap();
        assert!(t1.contains(&dot) && e.group(&gb).open_infos() == 1, "[sync/view] viewing clears nothing");

        // Handled in TUI 1 (opening it): TUI 2 follows.
        t1.key(KeyCode::Char('m')).await.unwrap();
        assert_eq!(e.group(&gb).open_infos(), 0, "[sync/tui] opened = handled");
        until(&mut t2, "TUI 2 drops the dot", |t| !t.contains(&dot) && !t.contains("🔔 1")).await;
        t1.key(KeyCode::Esc).await.unwrap();

        // Reopened by the CLI: both TUIs show it again; handled by the CLI: both clear.
        let id = e.notifications(&gb, true)[0].id.to_string();
        e.ok(&["notify", "reopen", &id]);
        for t in [&mut t1, &mut t2] {
            see(t, &dot).await;
        }
        // TUI 2 has the panel open while the CLI handles it: the row turns handled there too.
        e.ok_as(Some(as_task(&gb, &sb, None)), &["notify", "raise", "-k", "decision", "Both see this"]);
        see(&mut t2, " 2:beta !1 ").await;
        t2.key(KeyCode::Char('m')).await.unwrap();
        assert_eq!(notif_panel(&t2).items[0].title, "Both see this");
        let did = notif_panel(&t2).items[0].id.to_string();
        e.ok(&["notify", "ack", &did, "--by", "steward", "--reason", "decided in chat"]);
        until(&mut t2, "panel drops the decision handled elsewhere", |t| {
            notif_panel(t).items.iter().all(|n| n.id.to_string() != did)
        })
        .await;
        until(&mut t1, "TUI 1 drops !1", |t| !t.contains("!1")).await;
        t2.key(KeyCode::Esc).await.unwrap();

        // The worker is closed: its notification is settled; going to it shows beta's Main.
        e.ok(&["kill", &w.id]);
        for t in [&mut t1, &mut t2] {
            until(t, "no marks left", |t| !t.contains(&dot) && !t.contains("🔔 1")).await;
        }
        t1.key(KeyCode::Char('1')).await.unwrap();
        t1.key(KeyCode::Char('m')).await.unwrap();
        t1.key(KeyCode::Tab).await.unwrap();
        until(&mut t1, "handled page", |t| notif_panel(t).handled_tab && !notif_panel(t).items.is_empty()).await;
        let idx = notif_panel(&t1).items.iter().position(|n| n.task_id == w.id).expect("[lifecycle] kept as handled");
        assert!(t1.text().contains("was closed") || {
            for _ in 0..idx {
                t1.key(KeyCode::Down).await.unwrap();
            }
            t1.contains("was closed")
        }, "[lifecycle] reason shown:\n{}", t1.text());
        t1.key(KeyCode::Enter).await.unwrap();
        until(&mut t1, "beta's Main", |t| t.active_group_idx() == 1 && t.selected_task() == Some(sb.as_str())).await;
        assert!(t1.status_notice().unwrap_or("").contains("was closed"), "[lifecycle] {:?}", t1.status_notice());
    });
}

/// The notifications on/off switch in the TUI: the Settings row, the center's `o` key and its
/// switch button, with the key hint naming what `o` does. Off hides every marker (tab `!N` / `●`,
/// card markers, the bell's count; a muted 🔕 stays and still opens the center, which says it is
/// off and still lists the kept notifications). A change made by the CLI shows at once.
pub fn notifications_switch_in_settings_and_the_center() {
    let e = E2e::new("tui-notify-switch");
    let (g, s) = e.group_new("alpha", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "bw", "--pin", "--", "/bin/sh"]);
    e.ok_as(Some(as_task(&g, &s, None)), &["notify", "raise", "--task", &w.id, "-k", "decision", "Pick one"]);
    e.ok_as(Some(as_task(&g, &w.id, Some(&s))), &["report", "-s", "done", "Finished bw"]);

    block_on(async {
        let mut t = attach(&e).await;
        see(&mut t, " 1:alpha !1 ").await;
        see(&mut t, " 🔔 2 ").await;
        see(&mut t, "! t2 · bw").await;
        let marked_off = |t: &HeadlessTui| {
            t.contains(" 🔕 ") && !t.contains("🔔") && !t.contains("!1") && !t.contains("! t2 · bw") && !t.contains("● t2 · bw")
        };

        // Settings, row 5 "Notifications" (same < On > / < Off > style as the other rows).
        t.key(KeyCode::Char('S')).await.unwrap();
        see(&mut t, "Notifications                      < On >").await;
        for _ in 0..5 {
            t.key(KeyCode::Down).await.unwrap();
        }
        t.key(KeyCode::Right).await.unwrap();
        see(&mut t, "Notifications                      < Off >").await;
        // Row 7: Main's per-turn delegation reminder (on by default), a daemon setting too.
        see(&mut t, "Main: Delegation Reminder Per Turn < On >").await;
        t.key(KeyCode::Down).await.unwrap();
        t.key(KeyCode::Down).await.unwrap();
        t.key(KeyCode::Right).await.unwrap();
        see(&mut t, "Main: Delegation Reminder Per Turn < Off >").await;
        assert!(!settings(&e).await.delegation_reminder, "[reminder/settings] reaches the daemon");
        t.key(KeyCode::Left).await.unwrap();
        see(&mut t, "Main: Delegation Reminder Per Turn < On >").await;
        assert!(settings(&e).await.delegation_reminder, "[reminder/settings] back on");
        // Row 8: Main picks subtask model & effort by complexity (on by default).
        see(&mut t, "Main: Pick Subtask Model & Effort  < On >").await;
        t.key(KeyCode::Down).await.unwrap();
        t.key(KeyCode::Right).await.unwrap();
        see(&mut t, "Main: Pick Subtask Model & Effort  < Off >").await;
        assert!(!settings(&e).await.steward_picks_model, "[steward_picks_model/settings] reaches the daemon");
        t.key(KeyCode::Left).await.unwrap();
        see(&mut t, "Main: Pick Subtask Model & Effort  < On >").await;
        assert!(settings(&e).await.steward_picks_model, "[steward_picks_model/settings] back on");
        // Row 9: Auto-approve for newly spawned agent tasks (off by default).
        see(&mut t, "Auto-Approve New Agent Tasks       < Off >").await;
        t.key(KeyCode::Down).await.unwrap();
        t.key(KeyCode::Right).await.unwrap();
        see(&mut t, "Auto-Approve New Agent Tasks       < On >").await;
        assert!(settings(&e).await.auto_approve, "[auto_approve/settings] reaches the daemon");
        t.key(KeyCode::Left).await.unwrap();
        see(&mut t, "Auto-Approve New Agent Tasks       < Off >").await;
        assert!(!settings(&e).await.auto_approve, "[auto_approve/settings] back off");
        t.key(KeyCode::Esc).await.unwrap();
        assert!(!settings(&e).await.notifications_enabled, "[switch/settings] reaches the daemon");
        until(&mut t, "every marker hidden", marked_off).await;

        // The muted bell still opens the center: it says it is off, keeps the two listed.
        let bell = t.hit_map().bell_btn_rect.expect("bell");
        t.click(bell.x + 1, bell.y).await.unwrap();
        see(&mut t, "Notifications are off").await;
        see(&mut t, " 🔕 Off ").await;
        see(&mut t, "o turn on").await;
        assert_eq!(notif_panel(&t).items.len(), 2, "[switch/center] kept notifications listed");
        // `o` turns them on from the center.
        t.key(KeyCode::Char('o')).await.unwrap();
        see(&mut t, " 🔔 On ").await;
        see(&mut t, "o turn off").await;
        assert!(settings(&e).await.notifications_enabled, "[switch/center] o reaches the daemon");
        assert!(!t.contains("Notifications are off"), "[switch/center] note gone");
        // The switch button flips it too.
        let sw = t.hit_map().notif_switch_rect.expect("switch button");
        t.click(sw.x + 1, sw.y).await.unwrap();
        see(&mut t, " 🔕 Off ").await;
        assert!(!settings(&e).await.notifications_enabled, "[switch/center] click reaches the daemon");
        t.key(KeyCode::Esc).await.unwrap();
        until(&mut t, "markers hidden again", marked_off).await;

        // The CLI turns them on: the TUI follows without any key press.
        e.ok(&["notify", "on"]);
        until(&mut t, "markers back", |t| t.contains(" 1:alpha !1 ") && t.contains("! t2 · bw") && !t.contains("🔕")).await;
        e.ok(&["notify", "off"]);
        until(&mut t, "off again from the CLI", marked_off).await;
    });
}

/// The group directory in the status bar is cut with `…` (wide glyphs measured correctly) and
/// never runs into the `Ctrl-b q Detach` hint; when even that is too tight the hint goes first.
pub fn status_bar_path_keeps_clear_of_the_hint() {
    let e = E2e::new("tui-statusbar");
    let dir = e
        .project
        .join("项目-🚀火箭")
        .join("a-rather-long-directory-name-for-the-bar");
    std::fs::create_dir_all(&dir).unwrap();
    let dir_s = dir.display().to_string();
    let out = e.ok(&[
        "group", "new", "--name", "wide", "--dir", &dir_s, "--json", "--", "/bin/sh",
    ]);
    assert!(out.contains("\"id\""), "{out}");
    block_on(async {
        let mut t = attach(&e).await;
        see(&mut t, "1:wide").await;
        for (w, h) in [(200, 40), (120, 40), (100, 40), (80, 40), (64, 40)] {
            t.resize(w, h).await.unwrap();
            let bar = t.lines().last().cloned().unwrap_or_default();
            assert!(bar.contains("NORMAL"), "{w}: {bar:?}");
            if let Some(i) = bar.find("Ctrl-b q Detach") {
                assert!(
                    bar[..i].ends_with(' '),
                    "{w}: path runs into the hint: {bar:?}"
                );
            }
            if w >= 200 {
                assert!(
                    bar.contains(&dir_s) && bar.contains("Ctrl-b q Detach"),
                    "{w}: {bar:?}"
                );
            } else {
                assert!(
                    bar.contains("…") && bar.contains("for-the-bar"),
                    "{w}: leaf kept: {bar:?}"
                );
            }
        }
    });
}

/// `agstew show <file>` (run from a pane, like an agent would) opens a centered preview overlay
/// in the attached TUI (half blocks in the headless terminal); Esc / q close it and the workspace
/// is drawn again; a TUI that attaches later does not replay the old request; bad files are
/// refused by the CLI (SVG without a plugin that converts it too), and an undecodable one shows
/// its error in the overlay.
pub fn show_opens_an_image_overlay_and_esc_closes_it() {
    let e = E2e::new("tui-show");
    let (g, s) = e.group_new("pics", None, &["sh"]);
    let png = e.project.join("diagram.png");
    crate::support::write_png(&png, 200, 100);
    let svg = e.project.join("diagram.svg");
    std::fs::write(&svg, "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"20\" height=\"10\"/>").unwrap();
    let broken = e.project.join("broken.png");
    std::fs::write(&broken, b"not a png").unwrap();
    let notes = e.project.join("notes.txt");
    std::fs::write(&notes, b"hi").unwrap();

    // Refused before reaching the daemon.
    assert!(e.fails(&["show", "missing.png"]).contains("cannot read"));
    assert!(e.fails(&["show", "notes.txt"]).contains("cannot show .txt files"));
    let no_plugin = e.fails(&["show", "diagram.svg"]);
    assert!(no_plugin.contains("cannot show .svg files") && no_plugin.contains("plugin"), "{no_plugin}");

    block_on(async {
        let mut t = attach(&e).await;
        see(&mut t, " 1:pics ").await;
        let before = t.text();

        // Relative path, resolved against the caller's directory; sent from Main's pane.
        let out = e.ok_as(Some(as_task(&g, &s, None)), &["show", "diagram.png"]);
        assert!(out.contains(&png.display().to_string()), "{out}");
        see(&mut t, " diagram.png ").await;
        assert!(t.contains("Esc/q close · halfblocks"), "{}", t.text());
        // Rendered on a worker thread: the picture follows.
        until(&mut t, "half-block pixels", |t| t.contains("▀") || t.contains("▄")).await;

        // Other keys, and a click on the picture, do nothing while it is open (a click outside
        // closes it: see `clicking_an_inline_picture_opens_a_zoomable_overlay`).
        t.key(KeyCode::Char('x')).await.unwrap();
        let (px, py) = t.find("▀").or_else(|| t.find("▄")).unwrap();
        t.click(px, py).await.unwrap();
        assert!(t.contains(" diagram.png "), "{}", t.text());

        t.key(KeyCode::Esc).await.unwrap();
        until(&mut t, "overlay closed", |t| !t.contains("Esc/q close")).await;
        assert!(t.contains(" 1:pics ") && !t.contains("diagram.png"), "{}", t.text());
        assert_eq!(t.lines().len(), before.lines().count());

        // A TUI attaching now does not replay it.
        let mut late = attach(&e).await;
        late.tick().await.unwrap();
        assert!(!late.contains("Esc/q close"), "{}", late.text());

        // A file that cannot be decoded: the overlay says why; `q` closes it.
        e.ok(&["show", broken.to_str().unwrap()]);
        see(&mut t, " broken.png ").await;
        see(&mut late, " broken.png ").await;
        see(&mut t, "Cannot show").await;
        t.key(KeyCode::Char('q')).await.unwrap();
        until(&mut t, "overlay closed", |t| !t.contains("Esc/q close")).await;
    });
}

/// A socket in front of the real daemon that answers like a daemon older than plugins: `State`
/// without `plugins_rev` / `image_show`, and `GetPlugins` refused as an unknown request (what an
/// older daemon's parser says). Returns how many `GetPlugins` requests reached it.
fn old_daemon_proxy(real: &std::path::Path, at: &std::path::Path) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::Ordering;
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = UnixListener::bind(at).unwrap();
    let (real, counter) = (real.to_path_buf(), asked.clone());
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { return };
            let (real, counter) = (real.clone(), counter.clone());
            std::thread::spawn(move || {
                let Ok(daemon) = UnixStream::connect(&real) else { return };
                let mut from_daemon = BufReader::new(daemon.try_clone().unwrap());
                let mut to_daemon = daemon;
                let mut to_client = client.try_clone().unwrap();
                for line in BufReader::new(client).lines() {
                    let Ok(line) = line else { return };
                    let reply = if serde_json::from_str::<serde_json::Value>(&line)
                        .is_ok_and(|v| v == serde_json::to_value(RpcRequest::GetPlugins).unwrap())
                    {
                        counter.fetch_add(1, Ordering::SeqCst);
                        serde_json::to_string(&RpcResponse::Error {
                            message: "invalid JSON request: unknown variant `GetPlugins`".into(),
                        })
                        .unwrap()
                    } else {
                        if writeln!(to_daemon, "{line}").is_err() {
                            return;
                        }
                        let mut resp = String::new();
                        if from_daemon.read_line(&mut resp).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut v: serde_json::Value = serde_json::from_str(&resp).unwrap();
                        if v["type"] == "state" {
                            if let Some(state) = v.get_mut("data").and_then(|s| s.as_object_mut()) {
                                assert!(state.remove("plugins_rev").is_some(), "{resp}");
                                state.remove("image_show");
                            }
                        }
                        v.to_string()
                    };
                    if writeln!(to_client, "{reply}").is_err() {
                        return;
                    }
                }
            });
        }
    });
    asked
}

/// A TUI of this build attached to a daemon older than plugins (no `plugins_rev`, `GetPlugins`
/// unknown) asks it nothing about plugins and shows no error: it used to send `GetPlugins` on
/// every refresh and put the refusal in the status bar.
pub fn tui_on_a_daemon_without_plugins_never_asks_for_plugin_rules() {
    let e = E2e::new("tui-old-daemon");
    e.group_new("old", None, &["sh"]);
    let proxy = e.sock.with_file_name("old.sock");
    let asked = old_daemon_proxy(&e.sock, &proxy);
    block_on(async {
        let mut t = HeadlessTui::attach(&proxy, &e.project.display().to_string(), W, H)
            .await
            .expect("attach headless TUI through the proxy");
        t.disable_auto_copy();
        see(&mut t, " 1:old ").await;
        for _ in 0..5 {
            t.tick().await.unwrap();
        }
        assert!(!t.contains("unknown variant"), "{}", t.text());
    });
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0, "GetPlugins sent to an old daemon");
}

/// Manifest of the e2e plugin `demo`: the inline-image marker rule with a transform for
/// everything but PNG / JPEG, run by `bin/helper transform`.
pub const DEMO_PLUGIN: &str = r#"
name = "demo"
version = "0.2.0"
api = 1
description = "e2e plugin"

[[screen.match]]
regex = '⟪agstew:img\s*(/\S+?)\s*rows=(\d+)(?:\s*bg=(\S+?))?\s*⟫'
action = "image"
path = "$1"
rows = "$2"
bg = "$3"
hide_above = "agstew-img"
transform = { exec = "bin/helper", args = ["transform"], when = "ext not in [png, jpg, jpeg]", timeout_ms = 5000 }

[[guide]]
roles = ["worker"]
agents = ["claude"]
text = "DEMO-GUIDE: put a marker block in your reply."

[[command]]
name = "demo-cmd"
exec = "bin/helper"
args = ["cmd"]

[[sidebar.panel]]
title = "not a mount point"
"#;

/// The `demo` plugin's helper: `transform` records each request in `log` and answers with
/// `png` (or an error for a file named `broken*`); `cmd` echoes its arguments and exits 7.
pub fn demo_helper(png: &std::path::Path, log: &std::path::Path) -> String {
    format!(
        r#"case "$1" in
transform)
  req=$(cat)
  printf '%s\n' "$req" >> '{log}'
  case "$req" in *broken*) echo '{{"error":"cannot render broken"}}'; exit 0;; esac
  echo '{{"output":"{png}"}}'
  ;;
cmd)
  shift
  echo "demo-cmd args: $* plugin=$AGSTEW_PLUGIN_NAME"
  exit 7
  ;;
esac"#,
        log = log.display(),
        png = png.display()
    )
}

/// Cells of a picture in the `rows` x `cols` box whose top-left is (x, y).
fn picture_cells(t: &HeadlessTui, x: u16, y: u16, cols: u16, rows: u16) -> usize {
    (y..y + rows).flat_map(|yy| (x..x + cols).map(move |xx| (xx, yy))).filter(|(xx, yy)| t.picture_at(*xx, *yy)).count()
}

/// A `screen.match` plugin draws pictures over marker blocks printed in a pane (half blocks in
/// the headless TUI): PNG natively, SVG through the plugin's transform (called once per file and
/// size, then cached; a `bg=` asks it again with the colour), a helper error as a one-line badge; the picture follows the text when it
/// scrolls, disappears with it, and is hidden under a popup. `agstew show` uses the transform too.
pub fn plugin_markers_draw_inline_images_that_follow_the_text() {
    let e = E2e::new("tui-inline-images");
    let (g, s) = e.group_new("pics", None, &["sh"]);
    let png = e.project.join("pic.png");
    crate::support::write_png(&png, 120, 60);
    let svg = e.project.join("pic.svg");
    std::fs::write(&svg, "<svg/>").unwrap();
    let broken = e.project.join("broken.svg");
    std::fs::write(&broken, "<svg/>").unwrap();
    let log = e.root.join("transform.log");
    let dir = crate::support::write_plugin(&e, "demo", DEMO_PLUGIN, &demo_helper(&png, &log));
    e.ok(&["plugin", "install", dir.to_str().unwrap(), "--enable"]);
    // The marker block as Claude Code shows it: a line before, the fence's language on a row of
    // its own, the marker (with ` bg=$3` when given), N blank rows, a line after.
    let marker = e.script(
        "marker.sh",
        r#"printf 'before\n  agstew-img\n⟪agstew:img %s rows=%s%s⟫\n' "$1" "$2" "${3:+ bg=$3}"; i=0; while [ "$i" -lt "$2" ]; do echo; i=$((i+1)); done; echo after"#,
    );
    // A block as a renderer that squeezes empty lines leaves it: `rows=$2` asked for, `$3` rows
    // printed, each holding `$4` (U+2800 or nothing), then a line of text.
    let squeezed = e.script(
        "squeezed.sh",
        r#"printf 'before\n  agstew-img\n⟪agstew:img %s rows=%s⟫\n' "$1" "$2"; i=0; while [ "$i" -lt "$3" ]; do printf '%s\n' "$4"; i=$((i+1)); done; echo after"#,
    );
    // The label row (top of the picture) of the block whose `before` line is on screen.
    let top = |t: &HeadlessTui| t.find("before").map(|(x, y)| (x, y + 1));
    let _ = &g;

    block_on(async {
        let mut t = attach(&e).await;
        see(&mut t, " 1:pics ").await;

        // Fill the pane so that more output scrolls it.
        e.send(&s, "seq 1 80");
        see(&mut t, "79").await;
        // PNG: decoded by agstew, drawn from the label row (label and marker hidden),
        // left-aligned, within the 4 + 2 rows.
        e.send(&s, &format!("sh {marker} {} 4", png.display()));
        see(&mut t, "after").await;
        let (x, y) = top(&t).unwrap();
        until(&mut t, "PNG drawn", |t| t.picture_at(x, y)).await;
        assert!(!t.contains("⟪agstew:img") && !t.contains("agstew-img"), "marker shown:\n{}", t.text());
        assert_eq!(picture_cells(&t, 0, y + 6, W, 1), 0, "drawn past its placeholder");
        assert_eq!(picture_cells(&t, 0, y - 1, W, 1), 0, "drawn over the line before");
        assert!(!t.picture_at(x.saturating_sub(1), y), "not left-aligned on the block");
        let before = picture_cells(&t, x, y, W - x, 6);

        // More output scrolls the block up: the picture moves with it.
        e.send(&s, "echo one; echo two");
        until(&mut t, "text scrolled", |t| top(t).is_some_and(|(_, ny)| ny < y)).await;
        let (x2, y2) = top(&t).unwrap();
        until(&mut t, "picture moved", |t| t.picture_at(x2, y2)).await;
        assert_eq!(picture_cells(&t, x2, y2, W - x2, 6), before);
        assert_eq!(picture_cells(&t, 0, y2 + 6, W, 1), 0);

        // A popup over the screen hides it; closing it brings it back.
        t.key(KeyCode::Char('?')).await.unwrap();
        until(&mut t, "picture hidden under the popup", |t| picture_cells(t, 0, 0, W, H) == 0).await;
        t.key(KeyCode::Esc).await.unwrap();
        until(&mut t, "picture back", |t| t.picture_at(x2, y2)).await;

        // Cleared away: no picture left.
        e.send(&s, "clear");
        until(&mut t, "block gone", |t| !t.contains("before")).await;
        until(&mut t, "picture gone", |t| picture_cells(t, 0, 0, W, H) == 0).await;

        // SVG: through the transform helper (JSON request with the pixel box), cached.
        e.send(&s, &format!("seq 1 80; sh {marker} {} 3", svg.display()));
        see(&mut t, "after").await;
        let (x, y) = top(&t).unwrap();
        until(&mut t, "SVG drawn", |t| t.picture_at(x, y)).await;
        let req = std::fs::read_to_string(&log).unwrap();
        assert_eq!(req.lines().count(), 1, "{req}");
        // The pixel box: the picture's cells (3 rows + label + marker; the pane's width from the
        // block's column, less the last column) x the cell size (10x20 in the headless TUI).
        let pane_right = t.hit_map().panes[0].inner_rect.right();
        let width_px = (pane_right - x - 1) as u32 * 10;
        assert!(
            req.contains("pic.svg") && req.contains("\"height_px\":100") && req.contains(&format!("\"width_px\":{width_px}}}")) && req.contains("cache_dir"),
            "{req} (expected width_px {width_px}: x {x}, panes {:?})", t.hit_map().panes.iter().map(|p| p.inner_rect).collect::<Vec<_>>()
        );
        e.send(&s, "echo three");
        until(&mut t, "SVG moved", |t| top(t).is_some_and(|(_, ny)| ny < y)).await;
        let (x, y) = top(&t).unwrap();
        until(&mut t, "SVG drawn again", |t| t.picture_at(x, y)).await;
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1, "transform not cached");
        assert!(!req.contains("\"bg\""), "no bg asked: {req}");

        // The same SVG with `bg=`: another picture (the colour is part of the cache key), the
        // helper is asked again with the colour, and the marker stays hidden.
        e.send(&s, &format!("clear; seq 1 80; sh {marker} {} 3 '#232136'", svg.display()));
        see(&mut t, "after").await;
        let (x, y) = top(&t).unwrap();
        until(&mut t, "SVG with bg drawn", |t| t.picture_at(x, y)).await;
        assert!(!t.contains("⟪agstew:img") && !t.contains("bg="), "marker shown:\n{}", t.text());
        let reqs = std::fs::read_to_string(&log).unwrap();
        assert_eq!(reqs.lines().count(), 2, "{reqs}");
        assert!(reqs.lines().nth(1).unwrap().contains("\"bg\":\"#232136\""), "{reqs}");

        // Placeholder rows of U+2800: a hit like empty rows, the ⠀ rows hidden under the picture.
        e.send(&s, &format!("clear; seq 1 80; sh {squeezed} {} 3 3 ⠀", png.display()));
        see(&mut t, "after").await;
        let (x, y) = top(&t).unwrap();
        until(&mut t, "PNG over ⠀ rows", |t| t.picture_at(x, y)).await;
        assert!(!t.contains("⠀") && !t.contains("⟪agstew:img"), "placeholder shown:\n{}", t.text());
        assert_eq!(picture_cells(&t, 0, y + 5, W, 1), 0, "drawn past its placeholder");

        // Squeezed to 1 of 6 rows: drawn smaller, in the rows that are there (label + marker + 1).
        e.send(&s, &format!("clear; seq 1 80; sh {squeezed} {} 6 1 ''", png.display()));
        see(&mut t, "after").await;
        let (x, y) = top(&t).unwrap();
        until(&mut t, "PNG in the squeezed block", |t| t.picture_at(x, y)).await;
        assert_eq!(picture_cells(&t, 0, y + 3, W, 1), 0, "drawn over the text after the block");
        assert!(t.find("after").is_some_and(|(_, ay)| ay == y + 3), "{}", t.text());

        // No placeholder row left: a notice instead, marker and label hidden.
        e.send(&s, &format!("clear; seq 1 80; sh {squeezed} {} 6 0 ''", png.display()));
        see(&mut t, "demo: 占位行被裁掉，图片未显示").await;
        assert!(!t.contains("⟪agstew:img") && !t.contains("agstew-img"), "{}", t.text());
        let cells: Vec<_> = (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).filter(|&(x, y)| t.picture_at(x, y)).collect();
        assert!(cells.is_empty(), "picture cells {cells:?} with the notice:\n{}", t.text());

        // A helper error: a badge on the block's first row instead of the label, no picture.
        e.send(&s, &format!("clear; sh {marker} {} 3", broken.display()));
        see(&mut t, "demo: cannot render broken").await;
        assert_eq!(picture_cells(&t, 0, 0, W, H), 0);
        let (bx, by) = t.find("demo: cannot render broken").unwrap();
        assert_eq!(by, top(&t).unwrap().1, "badge not on the label row");
        assert!(bx > 0 && !t.contains("⟪agstew:img") && !t.contains("agstew-img"), "{}", t.text());

        // `agstew show` converts an SVG with the same transform.
        e.ok(&["show", svg.to_str().unwrap()]);
        see(&mut t, " pic.svg ").await;
        until(&mut t, "overlay picture", |t| picture_cells(t, 0, 0, W, H) > 0).await;
        t.key(KeyCode::Esc).await.unwrap();
        until(&mut t, "overlay closed", |t| !t.contains("Esc/q close")).await;

        // Disabled: no rule, no picture (the TUI follows the daemon's reload).
        e.send(&s, &format!("clear; sh {marker} {} 3", png.display()));
        see(&mut t, "after").await;
        let (x, y) = top(&t).unwrap();
        until(&mut t, "PNG drawn", |t| t.picture_at(x, y)).await;
        e.ok(&["plugin", "disable", "demo"]);
        until(&mut t, "picture gone after disable", |t| picture_cells(t, 0, 0, W, H) == 0).await;
        // Without the plugin the block is plain text again.
        see(&mut t, "⟪agstew:img").await;
        assert!(t.contains("agstew-img"), "{}", t.text());
    });
}

/// A click on an inline picture opens it in the overlay (half blocks in the headless TUI): the
/// marker's background is the default and has its own button next to transparent / white /
/// black; the wheel zooms around the pointer, a drag pans, `0` fits again, the buttons and `b`
/// switch the background, Esc / the close button / a click outside close it. A drag that starts
/// on a picture still selects text (and opens nothing).
pub fn clicking_an_inline_picture_opens_a_zoomable_overlay() {
    use agstew_tui::image_preview::{Backdrop, View};
    use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};
    let e = E2e::new("tui-picture-zoom");
    let (_g, s) = e.group_new("pics", None, &["sh"]);
    let png = e.project.join("pic.png");
    crate::support::write_png(&png, 800, 400);
    let log = e.root.join("transform.log");
    let dir = crate::support::write_plugin(&e, "demo", DEMO_PLUGIN, &demo_helper(&png, &log));
    e.ok(&["plugin", "install", dir.to_str().unwrap(), "--enable"]);
    let marker = e.script(
        "marker.sh",
        r#"printf 'before\n  agstew-img\n⟪agstew:img %s rows=%s%s⟫\n' "$1" "$2" "${3:+ bg=$3}"; i=0; while [ "$i" -lt "$2" ]; do echo; i=$((i+1)); done; echo after"#,
    );
    block_on(async {
        let mut t = attach(&e).await;
        see(&mut t, " 1:pics ").await;
        e.send(&s, &format!("clear; sh {marker} {} 6 '#232136'", png.display()));
        see(&mut t, "after").await;
        let (x, y) = t.find("before").map(|(x, y)| (x, y + 1)).unwrap();
        until(&mut t, "picture drawn", |t| t.picture_at(x, y)).await;

        // A drag that starts on the picture selects text, as anywhere in a pane.
        t.drag((x + 1, y + 1), (x + 6, y + 2)).await.unwrap();
        assert!(t.image_overlay().is_none(), "a drag opened the overlay");
        assert!(t.selection().is_some_and(|s| s.is_non_empty()), "no selection");

        // A click opens it.
        t.click(x + 2, y + 1).await.unwrap();
        until(&mut t, "overlay open", |t| t.image_overlay().is_some_and(|o| o.shown_view().is_some())).await;
        assert!(t.contains(" pic.png ") && t.contains("Esc/q close · halfblocks"), "{}", t.text());
        for label in [" transparent ", " white ", " black ", " #232136 "] {
            assert!(t.contains(label), "button {label:?} missing:\n{}", t.text());
        }
        assert_eq!(t.image_overlay().unwrap().backdrop, Backdrop::Marker([0x23, 0x21, 0x36]));
        see(&mut t, "zoom 100%").await;

        // Wheel: zoom in around the pointer (near the picture's top-left corner).
        let (_, title_y) = t.find(" pic.png ").unwrap();
        let (px, py) = (title_y + 1..H)
            .flat_map(|yy| (0..W).map(move |xx| (xx, yy)))
            .find(|&(xx, yy)| t.picture_at(xx, yy))
            .expect("overlay picture");
        for _ in 0..3 {
            t.mouse(MouseEventKind::ScrollUp, px + 5, py + 2, KeyModifiers::NONE).await.unwrap();
        }
        see(&mut t, "zoom 195%").await;
        until(&mut t, "zoomed view rendered", |t| t.image_overlay().and_then(|o| o.shown_view()).is_some_and(|v| v.zoom > 1.9)).await;
        let v = t.image_overlay().unwrap().shown_view().unwrap();
        assert!(v.cx < 0.5 && v.cy < 0.5, "not zoomed around the pointer: {v:?}");

        // Drag: pans (dragging left shows more of the right side).
        let (mx, my) = (px + 30, py + 6);
        t.drag((mx, my), (mx - 20, my)).await.unwrap();
        until(&mut t, "panned view rendered", |t| t.image_overlay().and_then(|o| o.shown_view()).is_some_and(|p| p.cx > v.cx)).await;
        assert!(t.image_overlay().is_some(), "a drag on the picture closed the overlay");

        // `0` fits again; `+` zooms in.
        t.key(KeyCode::Char('0')).await.unwrap();
        until(&mut t, "fitted again", |t| t.image_overlay().and_then(|o| o.shown_view()) == Some(View::default())).await;
        t.key(KeyCode::Char('+')).await.unwrap();
        see(&mut t, "zoom 125%").await;

        // Background buttons, and `b` to cycle.
        let (bx, by) = t.find(" white ").unwrap();
        t.click(bx + 1, by).await.unwrap();
        assert_eq!(t.image_overlay().unwrap().backdrop, Backdrop::White);
        t.key(KeyCode::Char('b')).await.unwrap();
        assert_eq!(t.image_overlay().unwrap().backdrop, Backdrop::Black);
        let (tx, ty) = t.find(" transparent ").unwrap();
        t.click(tx + 1, ty).await.unwrap();
        assert_eq!(t.image_overlay().unwrap().backdrop, Backdrop::Transparent);

        // Esc closes; the picture in the pane is back.
        t.key(KeyCode::Esc).await.unwrap();
        assert!(t.image_overlay().is_none());
        until(&mut t, "inline picture back", |t| t.picture_at(x, y)).await;

        // The close button closes it.
        t.click(x + 2, y + 1).await.unwrap();
        until(&mut t, "overlay open again", |t| t.image_overlay().is_some()).await;
        let (cx, cy) = t.find("[✕]").unwrap();
        t.click(cx + 1, cy).await.unwrap();
        assert!(t.image_overlay().is_none(), "close button");

        // A click outside closes it, and does nothing else (no pane focused under it).
        t.click(x + 2, y + 1).await.unwrap();
        until(&mut t, "overlay open a third time", |t| t.image_overlay().is_some()).await;
        t.mouse(MouseEventKind::Down(MouseButton::Left), 0, H - 1, KeyModifiers::NONE).await.unwrap();
        assert!(t.image_overlay().is_none(), "click outside");
        t.mouse(MouseEventKind::Up(MouseButton::Left), 0, H - 1, KeyModifiers::NONE).await.unwrap();
    });
}
