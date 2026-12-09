//! Daemon-owned layout state driven through the CLI: card order, session columns, vertical
//! splits, pin / unpin, size weights, removal on kill, and on-demand Git Worktrees.

use crate::support::{as_task, runner::Test, E2e};

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "layout";
        card_order_appends_and_reorders,
        session_columns_pin_split_unsplit_and_resize,
        dropped_boxes_get_sensible_default_sizes,
        session_pages_create_move_and_stay_dense,
        killed_tasks_leave_every_layout_structure,
        spawn_pin_defaults_and_live_group_directory,
        worktree_is_opt_in_isolated_and_cleaned_up_safely,
    ]
}

fn order(e: &E2e, g: &str) -> Vec<String> {
    e.group(g).card_grid.rows.concat()
}

fn columns(e: &E2e, g: &str) -> Vec<Vec<String>> {
    e.group(g)
        .session_columns
        .iter()
        .map(|c| c.panes.iter().map(|p| p.task_id.clone()).collect())
        .collect()
}

pub fn card_order_appends_and_reorders() {
    let e = E2e::new("cards");
    let (g, s) = e.group_new("cards", None, &["/bin/sh"]);
    assert_eq!(e.group(&g).card_grid.rows, vec![vec![s.clone()]]);
    let ids: Vec<String> = (0..3)
        .map(|i| e.spawn(Some(as_task(&g, &s, None)), &["-t", &format!("w{i}"), "--", "/bin/sh"]).id)
        .collect();
    assert_eq!(order(&e, &g), vec!["g1.t1", "g1.t2", "g1.t3", "g1.t4"], "new cards append in spawn order");

    assert!(e.ok(&["layout", "move-card", "-g", &g, &ids[2], "--index", "1"]).contains("ok order=g1.t1,g1.t4,g1.t2,g1.t3"));
    assert!(e.ok(&["layout", "move-card", "-g", &g, "t1", "--last"]).contains("ok order=g1.t4,g1.t2,g1.t3,g1.t1"));
    // Index counts positions before the moving card is removed (insert before the card there).
    assert!(e.ok(&["layout", "move-card", "-g", &g, "t4", "--index", "3"]).contains("ok order=g1.t2,g1.t3,g1.t4,g1.t1"));
    assert_eq!(order(&e, &g), vec!["g1.t2", "g1.t3", "g1.t4", "g1.t1"], "order persists in the daemon");
}

pub fn session_columns_pin_split_unsplit_and_resize() {
    let e = E2e::new("sessions");
    let (g, s) = e.group_new("sess", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);
    let a = e.spawn(Some(st), &["-t", "a", "--pin", "--", "/bin/sh"]).id;
    let b = e.spawn(Some(st), &["-t", "b", "--", "/bin/sh"]).id;
    assert_eq!(columns(&e, &g), vec![vec![s.clone()], vec![a.clone()]], "steward pinned first, --pin appends a column");
    assert!(!e.task(&b).pinned);

    e.ok(&["pin", &b]);
    assert_eq!(columns(&e, &g).len(), 3);
    assert!(e.task(&b).pinned);

    // Vertical split: move b under a in column 1, then reorder inside the split.
    assert!(e.ok(&["layout", "move-session", "-g", &g, &b, "--col", "1", "--split-index", "1"]).contains("ok session_columns=2"));
    assert_eq!(columns(&e, &g), vec![vec![s.clone()], vec![a.clone(), b.clone()]]);
    e.ok(&["layout", "move-session", "-g", &g, &b, "--col", "1", "--split-index", "0"]);
    assert_eq!(columns(&e, &g)[1], vec![b.clone(), a.clone()]);

    // Pane heights inside the split and column widths.
    let out = e.ok(&["layout", "resize", "-g", &g, "--col", "1", "1", "3"]);
    assert!(out.starts_with("ok weights="), "{out}");
    let grp = e.group(&g);
    let w: Vec<u16> = grp.session_columns[1].panes.iter().map(|p| p.weight).collect();
    assert_eq!(w[1], 3 * w[0], "lower pane 3x taller: {w:?}");
    e.ok(&["layout", "resize", "-g", &g, "2", "1"]);
    let grp = e.group(&g);
    assert_eq!(grp.session_columns[0].weight, 2 * grp.session_columns[1].weight);
    // One extra trailing weight sizes the temporary preview column; anything longer is rejected.
    e.ok(&["layout", "resize", "-g", &g, "2", "1", "3"]);
    assert_eq!(e.group(&g).preview_weight, 3 * e.group(&g).session_columns[1].weight);
    assert!(e.fails(&["layout", "resize", "-g", &g, "1", "2", "3", "4"]).contains("weight"), "length mismatch is rejected");

    // Unsplit back into its own column, then unpin entirely.
    e.ok(&["layout", "move-session", "-g", &g, &b, "--col", "2"]);
    assert_eq!(columns(&e, &g), vec![vec![s.clone()], vec![a.clone()], vec![b.clone()]]);
    e.ok(&["unpin", &a]);
    assert_eq!(columns(&e, &g), vec![vec![s.clone()], vec![b.clone()]]);
    assert!(!e.task(&a).pinned);
    let list = e.ok(&["group", "list"]);
    assert!(list.contains("session_cols=2"), "{list}");
}

pub fn session_pages_create_move_and_stay_dense() {
    let e = E2e::new("pages");
    let (g, s) = e.group_new("pages", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);
    let a = e.spawn(Some(st), &["-t", "a", "--pin", "--", "/bin/sh"]).id;
    let b = e.spawn(Some(st), &["-t", "b", "--pin", "--", "/bin/sh"]).id;
    let pages = |e: &E2e| -> Vec<(String, u32)> {
        e.group(&g)
            .session_columns
            .iter()
            .map(|c| (c.panes[0].task_id.clone(), c.page))
            .collect()
    };
    assert!(pages(&e).iter().all(|(_, p)| *p == 0), "everything starts on page 0");

    // `--page <page_count>` creates a new page.
    let out = e.ok(&["layout", "move-session", "-g", &g, &b, "--page", "1", "--col", "0"]);
    assert!(out.contains("pages=2"), "{out}");
    assert_eq!(pages(&e), vec![(s.clone(), 0), (a.clone(), 0), (b.clone(), 1)]);
    e.ok(&["layout", "move-session", "-g", &g, &a, "--page", "1", "--col", "0"]);
    assert_eq!(pages(&e), vec![(s.clone(), 0), (a.clone(), 1), (b.clone(), 1)], "columns stay sorted by page");

    // Emptying a page keeps page numbers dense.
    e.ok(&["layout", "move-session", "-g", &g, &s, "--page", "1", "--col", "2"]);
    let after = pages(&e);
    assert!(after.iter().all(|(_, p)| *p == 0), "the emptied page 0 collapses: {after:?}");
    assert_eq!(after.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>(), vec![a, b, s]);
}

pub fn killed_tasks_leave_every_layout_structure() {
    let e = E2e::new("kill-layout");
    let (g, s) = e.group_new("k", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);
    let a = e.spawn(Some(st), &["-t", "a", "--pin", "--", "/bin/sh"]).id;
    let b = e.spawn(Some(st), &["-t", "b", "--pin", "--", "/bin/sh"]).id;
    e.ok(&["layout", "move-session", "-g", &g, &b, "--col", "1", "--split-index", "1"]);
    e.ok(&["kill", &a]);
    let grp = e.group(&g);
    assert_eq!(grp.card_grid.rows.concat(), vec![s.clone(), b.clone()]);
    assert_eq!(columns(&e, &g), vec![vec![s.clone()], vec![b.clone()]], "split collapses when a pane is killed");
    assert!(grp.tasks.iter().all(|t| t.id != a));
}

/// `agstew spawn` pinning defaults and the group directory following Main's live cwd.
pub fn spawn_pin_defaults_and_live_group_directory() {
    let e = E2e::new("spawn-defaults");
    let (g, s) = e.group_new("defaults", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);

    // From inside a task (an agent spawning work): unpinned unless --pin.
    assert!(!e.spawn(Some(st), &["-t", "inner", "--", "/bin/sh"]).pinned);
    assert!(e.spawn(Some(st), &["-t", "inner-pin", "--pin", "--", "/bin/sh"]).pinned);
    // From an outside terminal: follows the "Pin New Tasks by Default" setting (on), --no-pin wins.
    assert!(e.spawn(None, &["-t", "outer", "-g", &g, "--", "/bin/sh"]).pinned);
    assert!(!e.spawn(None, &["-t", "outer-nopin", "-g", &g, "--no-pin", "--", "/bin/sh"]).pinned);

    // The group directory is Main's live cwd: `cd` in Main moves it, and new tasks start there.
    let sub = e.project.join("sub dir");
    std::fs::create_dir_all(&sub).unwrap();
    e.send(&s, &format!("cd '{}'", sub.display()));
    e.wait_until("group follows Main's cwd", || e.group(&g).root_dir == sub.display().to_string());
    assert_eq!(e.task(&s).cwd, sub.display().to_string());
    let follow = e.spawn(Some(st), &["-t", "follows", "--", "/bin/sh"]);
    assert_eq!(follow.cwd, sub.display().to_string());
    e.send(&follow.id, "cd ..");
    e.wait_task(&follow.id, "worker cwd is live too", |t| t.cwd == e.project.display().to_string());
}

pub fn worktree_is_opt_in_isolated_and_cleaned_up_safely() {
    let e = E2e::builder("worktree").git_repo().build();
    let (g, s) = e.group_new("wt", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);

    let plain = e.spawn(Some(st), &["-t", "shared", "--", "/bin/sh"]);
    assert_eq!(plain.cwd, e.project.display().to_string(), "worktrees are off by default");
    assert!(plain.worktree_name.is_none());

    let w = e.spawn(Some(st), &["-t", "isolated", "--worktree", "Feat Auth", "--", "/bin/sh"]);
    let slug = w.worktree_name.clone().unwrap();
    let wt_dir = std::path::PathBuf::from(w.worktree_path.clone().unwrap());
    assert!(wt_dir.starts_with(e.project.join(".agstew/worktrees")), "{wt_dir:?}");
    assert_eq!(w.cwd, wt_dir.display().to_string());
    assert!(wt_dir.join("README.md").exists());
    assert!(e.git(&["branch", "--list"]).contains(&format!("agstew/{slug}")));
    e.send(&w.id, "pwd; git rev-parse --abbrev-ref HEAD");
    e.wait_log(&w.id, &format!("agstew/{slug}"));
    assert!(e.ok(&["status", &w.id]).contains(&format!("worktree={slug}")));

    // The managed dir never shows up as untracked noise in the main checkout.
    let exclude = std::fs::read_to_string(e.project.join(".git/info/exclude")).unwrap();
    assert!(exclude.lines().any(|l| l.trim() == "/.agstew/"), "{exclude}");
    assert!(!e.git(&["status", "--porcelain"]).contains(".agstew"));

    // kill without --cleanup-worktree keeps the checkout; with it, the managed dir is removed.
    let keep = e.spawn(Some(st), &["-t", "keep", "--worktree", "keep-me", "--", "/bin/sh"]);
    e.ok(&["kill", &keep.id]);
    assert!(std::path::Path::new(keep.worktree_path.as_deref().unwrap()).exists());

    // A worktree shared by another live task is never removed from under it.
    let twin = e.spawn(Some(st), &["-t", "twin", "--worktree", "Feat Auth", "--", "/bin/sh"]);
    assert_eq!(twin.worktree_path, w.worktree_path, "same name attaches the existing worktree");
    e.ok(&["kill", &w.id, "--cleanup-worktree"]);
    assert!(wt_dir.exists(), "still used by the twin task");
    e.ok(&["kill", &twin.id, "--cleanup-worktree"]);
    assert!(!wt_dir.exists(), "managed worktree must be removed once unused");
    assert!(!e.git(&["branch", "--list"]).contains(&format!("agstew/{slug}")), "its branch is deleted too");

    // Outside a git repository `--worktree` is a clean error.
    let (g2, s2) = {
        let dir = e.root.join("not-a-repo");
        std::fs::create_dir_all(&dir).unwrap();
        let gi: agstew_proto::WorkGroupInfo = serde_json::from_str(&e.ok(&[
            "group", "new", "--name", "norepo", "--json", "--dir", dir.to_str().unwrap(), "--", "/bin/sh",
        ]))
        .unwrap();
        (gi.id, gi.steward_id)
    };
    let out = e.run_as(Some(as_task(&g2, &s2, None)), &["spawn", "-t", "x", "--worktree", "nope", "--", "/bin/sh"]);
    assert_ne!(out.code, Some(0), "worktree outside git must fail: {out:?}");
}

fn col_weights(e: &E2e, g: &str) -> Vec<u16> {
    e.group(g).session_columns.iter().map(|c| c.weight).collect()
}

fn pane_weights(e: &E2e, g: &str, col: usize) -> Vec<u16> {
    e.group(g).session_columns[col].panes.iter().map(|p| p.weight).collect()
}

/// Bug 54: a box dropped into a row / column copies the narrowest (shortest) sibling; the others
/// shrink proportionally (their ratios are kept), and the TUI never renders a box below its
/// minimum size.
pub fn dropped_boxes_get_sensible_default_sizes() {
    let e = E2e::new("drop-sizes");
    let (g, s) = e.group_new("sizes", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);
    let a = e.spawn(Some(st), &["-t", "a", "--pin", "--", "/bin/sh"]).id;
    let b = e.spawn(Some(st), &["-t", "b", "--pin", "--", "/bin/sh"]).id;
    let c = e.spawn(Some(st), &["-t", "c", "--", "/bin/sh"]).id;

    // Equal widths: a newcomer is as wide as the others.
    e.ok(&["pin", &c]);
    let w = col_weights(&e, &g);
    assert!(w.iter().all(|&x| x == w[0]), "{w:?}");

    // Tuned widths 6:3:1:… — the dropped column copies the narrowest; the ratios stay.
    e.ok(&["layout", "resize", "-g", &g, "6000", "3000", "1000", "2000"]);
    e.ok(&["layout", "move-session", "-g", &g, &c, "--col", "1"]);
    let order: Vec<String> = columns(&e, &g).into_iter().map(|c| c[0].clone()).collect();
    assert_eq!(order, vec![s.clone(), c.clone(), a.clone(), b.clone()]);
    assert_eq!(col_weights(&e, &g), vec![6000, 1000, 3000, 1000]);

    // Single box: splitting it gives a 50/50 column; then a 2:1 column gets a third pane as short
    // as the shortest with the other two still 2:1.
    e.ok(&["layout", "move-session", "-g", &g, &c, "--col", "2", "--split-index", "1"]);
    let pw = pane_weights(&e, &g, 1);
    assert_eq!(pw[0], pw[1], "{pw:?}");
    e.ok(&["layout", "resize", "-g", &g, "--col", "1", "2", "1"]);
    let (before0, before1) = (pane_weights(&e, &g, 1)[0], pane_weights(&e, &g, 1)[1]);
    e.ok(&["layout", "move-session", "-g", &g, &b, "--col", "1", "--split-index", "0"]);
    let pw = pane_weights(&e, &g, 1);
    assert_eq!(pw, vec![before1, before0, before1], "{pw:?}");
    // Dragging a pane out: the others keep their ratio and fill the freed space.
    e.ok(&["layout", "move-session", "-g", &g, &b, "--col", "3"]);
    assert_eq!(pane_weights(&e, &g, 1), vec![before0, before1]);

    // Minimum size: even a near-zero weight renders at least the minimum width / height.
    e.ok(&["layout", "resize", "-g", &g, "9997", "1", "1"]);
    e.ok(&["layout", "resize", "-g", &g, "--col", "1", "9999", "1"]);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut t = agstew_tui::HeadlessTui::attach(&e.sock, &e.project.display().to_string(), 160, 48)
            .await
            .unwrap();
        t.tick().await.unwrap();
        let panes = t.hit_map().panes.clone();
        assert!(panes.len() >= 4, "{}", t.text());
        for p in &panes {
            assert!(
                p.outer_rect.width >= agstew_tui::render::SESSION_MIN_BOX_WIDTH
                    && p.outer_rect.height >= agstew_tui::render::SESSION_MIN_BOX_HEIGHT,
                "{} rendered below the minimum: {:?}\n{}",
                p.task_id,
                p.outer_rect,
                t.text()
            );
        }
    });
}
