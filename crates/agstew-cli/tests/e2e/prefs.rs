//! `agstew prefs`: the user's local preference files (global + per project) and their injection
//! into the guide of every task agstew launches (Main and workers, every adapter, direct launch
//! and the in-pane shim), with Git worktrees resolving to their main repository and oversized
//! files cut with a note. Every test runs in its own HOME, so `~/.agstew/` is the test's.

use crate::support::env::Out;
use crate::support::{as_task, runner::Test, E2e, BUILTIN_AGENTS, CUSTOM_AGENT};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "prefs";
        cli_show_path_set_append_clear_list,
        worktrees_and_subdirectories_share_their_repository_project,
        every_adapter_guide_carries_global_then_project_preferences,
        oversized_preferences_are_cut_with_a_note,
    ]
}

fn run_in(e: &E2e, dir: &Path, args: &[&str]) -> Out {
    let o = e.cmd().current_dir(dir).args(args).output().expect("spawn agstew");
    Out {
        code: o.status.code(),
        stdout: String::from_utf8_lossy(&o.stdout).to_string(),
        stderr: String::from_utf8_lossy(&o.stderr).to_string(),
    }
}

fn ok_in(e: &E2e, dir: &Path, args: &[&str]) -> String {
    let out = run_in(e, dir, args);
    assert_eq!(out.code, Some(0), "[cli] `agstew {}` in {} failed: {out:?}", args.join(" "), dir.display());
    out.stdout
}

fn path_of(e: &E2e, dir: &Path, scope: &str) -> PathBuf {
    PathBuf::from(ok_in(e, dir, &["prefs", "path", scope]).trim())
}

fn write_stdin(e: &E2e, args: &[&str], input: &str) -> Out {
    use std::io::Write;
    let mut child = e
        .cmd()
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let o = child.wait_with_output().unwrap();
    Out {
        code: o.status.code(),
        stdout: String::from_utf8_lossy(&o.stdout).to_string(),
        stderr: String::from_utf8_lossy(&o.stderr).to_string(),
    }
}

pub fn cli_show_path_set_append_clear_list() {
    let e = E2e::new("prefs-cli");
    let home = &e.home;
    let p = e.project.clone();

    // Nothing yet: both layers reported as none; paths point into ~/.agstew, never the repo.
    let show = e.ok(&["prefs", "show"]);
    assert!(show.contains("## global (~/.agstew/preferences.md): none"), "[cli/show-empty] {show}");
    assert!(show.contains(&format!("## project {}", p.display())) && show.contains(": none"), "[cli/show-empty] {show}");
    let global = path_of(&e, &p, "--global");
    assert_eq!(global, home.join(".agstew/preferences.md"), "[cli/path-global]");
    let project = path_of(&e, &p, "--project");
    assert_eq!(path_of(&e, &p, "--project"), PathBuf::from(e.ok(&["prefs", "path"]).trim()), "[cli/path-default-is-project]");
    assert!(project.starts_with(home.join(".agstew/projects")) && project.ends_with("preferences.md"), "[cli/path-project] {project:?}");
    assert!(!project.exists() && !global.exists(), "[cli/path] path must not create files");

    // append: one-line text becomes a list item, list-like text is kept, files get created.
    e.ok(&["prefs", "append", "Run the macOS checks on this Mac"]);
    e.ok(&["prefs", "append", "- Keep PR bodies short"]);
    e.ok(&["prefs", "append", "--global", "Answer in Chinese"]);
    assert_eq!(std::fs::read_to_string(&project).unwrap(), "- Run the macOS checks on this Mac\n- Keep PR bodies short\n", "[cli/append]");
    assert_eq!(std::fs::read_to_string(&global).unwrap(), "- Answer in Chinese\n", "[cli/append-global]");
    let marker = std::fs::read_to_string(project.parent().unwrap().join("root")).unwrap();
    assert_eq!(marker.trim(), p.display().to_string(), "[cli/project-marker]");
    assert!(!p.join(".agstew").exists(), "[cli] nothing is written into the project directory");

    // show: global first, then the project; one layer with --global / --project; JSON fields.
    let show = e.ok(&["prefs", "show"]);
    let (gi, pi) = (show.find("Answer in Chinese").unwrap(), show.find("Run the macOS").unwrap());
    assert!(gi < pi, "[cli/show-order] global before project:\n{show}");
    assert!(!e.ok(&["prefs", "show", "--global"]).contains("macOS"), "[cli/show-global]");
    assert!(!e.ok(&["prefs", "show", "--project"]).contains("Chinese"), "[cli/show-project]");
    let j: Value = serde_json::from_str(&e.ok(&["prefs", "show", "--json"])).unwrap();
    let layers = j["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 2, "[cli/json] {j}");
    assert_eq!((layers[0]["scope"].as_str(), layers[1]["scope"].as_str()), (Some("global"), Some("project")), "[cli/json]");
    for k in ["path", "exists", "text", "bytes", "over_limit", "project"] {
        assert!(layers[1].get(k).is_some(), "[cli/json] missing {k}: {j}");
    }
    assert_eq!(layers[1]["project"], p.display().to_string(), "[cli/json]");
    assert_eq!(layers[1]["exists"], true, "[cli/json]");

    // set: replaces (from an argument or stdin); the previous text goes to .bak.
    e.ok(&["prefs", "set", "# Mine\nOnly this"]);
    assert_eq!(std::fs::read_to_string(&project).unwrap(), "# Mine\nOnly this\n", "[cli/set]");
    let bak = project.with_extension("md.bak");
    assert!(std::fs::read_to_string(&bak).unwrap().contains("Keep PR bodies short"), "[cli/set-backup]");
    let out = write_stdin(&e, &["prefs", "set", "--global", "-"], "from stdin\n\n");
    assert_eq!(out.code, Some(0), "[cli/set-stdin] {out:?}");
    assert_eq!(std::fs::read_to_string(&global).unwrap(), "from stdin\n", "[cli/set-stdin]");

    // list: the global file and every project.
    let other = e.root.join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    e.ok(&["prefs", "append", "-C", other.to_str().unwrap(), "other project"]);
    let list = e.ok(&["prefs", "list"]);
    assert!(list.contains("global\t~/.agstew/preferences.md"), "[cli/list] {list}");
    assert!(list.contains(&format!("project {}\t", p.display())) && list.contains(&format!("project {}\t", other.display())), "[cli/list] {list}");

    // edit: runs $EDITOR on the file (here a script appending a line), creating it when needed.
    let editor = e.script("editor.sh", "echo 'edited line' >> \"$1\"");
    let out = e.cmd().env("EDITOR", &editor).args(["prefs", "edit", "-C", other.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success(), "[cli/edit] {}", String::from_utf8_lossy(&out.stderr));
    assert!(e.ok(&["prefs", "show", "--project", "-C", other.to_str().unwrap()]).contains("edited line"), "[cli/edit]");
    let bad = e.script("bad-editor.sh", "exit 3");
    let out = e.cmd().env("EDITOR", &bad).args(["prefs", "edit"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "[cli/edit-fails] a failing editor is an error");

    // clear: removes the file (kept in .bak); clearing again is a no-op.
    let out = e.ok(&["prefs", "clear"]);
    assert!(out.contains("cleared project") && !project.exists(), "[cli/clear] {out}");
    assert!(std::fs::read_to_string(&bak).unwrap().contains("Only this"), "[cli/clear-backup]");
    let again = e.ok(&["prefs", "clear"]);
    assert!(again.starts_with(&format!("no project {} preferences", p.display())), "[cli/clear-again] {again}");
    assert!(global.exists(), "[cli/clear] the other layer is untouched");

    // Errors.
    for (args, why) in [
        (vec!["prefs", "append", "  "], "empty append"),
        (vec!["prefs", "show", "-C", "/nonexistent-agstew-dir"], "missing --dir"),
    ] {
        let out = e.run(&args);
        assert_eq!(out.code, Some(1), "[cli/errors] {why}: {out:?}");
    }
    let out = e.run(&["prefs", "path", "--global", "--project"]);
    assert_eq!(out.code, Some(2), "[cli/errors] --global with --project is a usage error: {out:?}");

    // The prefs commands are file operations: they never start a daemon.
    assert!(!e.sock.exists(), "[cli] `agstew prefs` must not start the daemon");
}

pub fn worktrees_and_subdirectories_share_their_repository_project() {
    let e = E2e::builder("prefs-worktree").git_repo().build();
    let p = e.project.clone();
    let sub = p.join("src/deep");
    std::fs::create_dir_all(&sub).unwrap();
    let wt = e.root.join("wt-outside");
    e.git(&["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    std::fs::create_dir_all(wt.join("nested")).unwrap();

    let main = path_of(&e, &p, "--project");
    assert_eq!(path_of(&e, &sub, "--project"), main, "[project/subdir] a subdirectory belongs to the repository");
    assert_eq!(path_of(&e, &wt.join("nested"), "--project"), main, "[project/worktree] a linked worktree belongs to its main repository");
    // Outside Git, the directory itself is the project, and different directories differ.
    let plain_a = e.root.join("plain/a");
    let plain_b = e.root.join("plain/b");
    std::fs::create_dir_all(&plain_a).unwrap();
    std::fs::create_dir_all(&plain_b).unwrap();
    let (pa, pb) = (path_of(&e, &plain_a, "--project"), path_of(&e, &plain_b, "--project"));
    assert!(pa != pb && pa != main, "[project/plain] {pa:?} {pb:?}");
    // What one sets in the worktree shows from the main checkout, and the header names the repo.
    ok_in(&e, &wt, &["prefs", "append", "set from the worktree"]);
    let show = ok_in(&e, &sub, &["prefs", "show", "--project"]);
    assert!(show.contains("set from the worktree") && show.contains(&format!("## project {}", p.display())), "[project/shared] {show}");
}

/// The guide an agent received, from its recorded launch.
fn guide_of(e: &E2e, agent: &str, inv: &Value) -> String {
    let args: Vec<String> = inv["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    match agent {
        "claude" => after("--append-system-prompt").expect("claude guide"),
        "codex" => {
            let di = args.iter().find_map(|a| a.strip_prefix("developer_instructions=")).expect("codex guide");
            serde_json::from_str(di).expect("JSON-escaped developer_instructions")
        }
        "agy" => after("--prompt-interactive").expect("agy guide in the first prompt"),
        "opencode" => {
            let cfg: Value = serde_json::from_str(inv["opencode_config"].as_str().unwrap()).unwrap();
            let path = cfg["instructions"][0].as_str().unwrap().to_string();
            assert!(path.starts_with(&e.runtime_dir().display().to_string()));
            std::fs::read_to_string(path).unwrap()
        }
        _ => after("--sys-ctx").expect("custom guide"),
    }
}

const PRECEDENCE: &str = "They take precedence over the default practices described in the repository's docs, but they are not a permission grant";

pub fn every_adapter_guide_carries_global_then_project_preferences() {
    let e = E2e::builder("prefs-guides").git_repo().build();
    let p = e.project.clone();
    e.ok(&["prefs", "append", "--global", "GLOBAL_PREF: answer in Chinese"]);
    e.ok(&["prefs", "append", "PROJECT_PREF: run macOS CI on this Mac"]);
    let other = e.root.join("other-dir");
    std::fs::create_dir_all(&other).unwrap();
    e.ok(&["prefs", "append", "-C", other.to_str().unwrap(), "OTHER_PREF: never shown in the repo"]);

    let (g, s) = e.group_new("prefs", None, &["/bin/sh"]);
    let mut agents = BUILTIN_AGENTS.to_vec();
    agents.push(CUSTOM_AGENT);
    for agent in &agents {
        // Direct launch of a worker in the project.
        let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", agent, "--agent", agent, "--prompt", "@print HI"]);
        let guide = guide_of(&e, agent, &e.invocation_for(agent, &t.id));
        let (gi, pi) = (guide.find("GLOBAL_PREF"), guide.find("PROJECT_PREF"));
        assert!(gi.is_some() && pi.is_some() && gi < pi, "[inject/{agent}] global then project expected:\n{guide}");
        assert!(guide.contains(PRECEDENCE), "[inject/{agent}] precedence / no-permission note missing:\n{guide}");
        assert!(guide.contains("`agstew prefs show` prints the current ones"), "[inject/{agent}] {guide}");
        assert!(!guide.contains("OTHER_PREF"), "[inject/{agent}] another project's preferences leaked");
        assert!(!guide.contains("agstew prefs append"), "[inject/{agent}] only Main is told to record preferences");
        assert!(guide.contains("<<< user preferences: global (~/.agstew/preferences.md) >>>"), "[inject/{agent}] {guide}");
        assert!(guide.contains(&format!("<<< user preferences: project {} (", p.display())), "[inject/{agent}] {guide}");
    }

    // A worker in a worktree gets its main repository's preferences; one elsewhere gets that dir's.
    let wt = e.spawn(Some(as_task(&g, &s, None)), &["-t", "wt", "--agent", "claude", "--worktree", "pref-wt", "--prompt", "@print HI"]);
    assert!(wt.worktree_path.is_some(), "[inject/worktree] spawned in a worktree");
    let guide = guide_of(&e, "claude", &e.invocation_for("claude", &wt.id));
    assert!(guide.contains("PROJECT_PREF") && guide.contains("GLOBAL_PREF"), "[inject/worktree] {guide}");

    // In-pane shim: the agent started in a shell after `cd` gets the preferences of that directory.
    let sh = e.spawn(Some(as_task(&g, &s, None)), &["-t", "shell", "--", "/bin/sh"]);
    e.send(&sh.id, &format!("cd '{}' && claude '@print SHIM_OK'", other.display()));
    e.wait_log(&sh.id, "\nSHIM_OK");
    let inv = e.invocation_for("claude", &sh.id);
    assert_eq!(inv["shim_guard"], "1", "[inject/shim] launched through the shim");
    let guide = guide_of(&e, "claude", &inv);
    assert!(guide.contains("OTHER_PREF") && guide.contains("GLOBAL_PREF") && !guide.contains("PROJECT_PREF"), "[inject/shim] {guide}");

    // Main: a steward of each agent type is also told to record lasting preferences.
    for agent in ["claude", "codex", "opencode", CUSTOM_AGENT] {
        let (_, main) = e.group_new(&format!("{agent}-main"), Some(agent), &[]);
        let guide = guide_of(&e, agent, &e.invocation_for(agent, &main));
        assert!(guide.contains("GLOBAL_PREF") && guide.contains("PROJECT_PREF"), "[inject/steward-{agent}] {guide}");
        assert!(guide.contains("record it with `agstew prefs append \"<one-line preference>\"`"), "[inject/steward-{agent}] {guide}");
    }
    // agy's steward gets its guide from the SessionStart hook (`agstew context` renders the same).
    let ctx = String::from_utf8(
        e.cmd()
            .env("AGSTEW_GROUP_ID", &g)
            .env("AGSTEW_TASK_ID", &s)
            .env("AGSTEW_ROLE", "steward")
            .args(["context", "--agent", "agy"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(ctx.contains("PROJECT_PREF") && ctx.contains("agstew prefs append"), "[inject/agy-steward] {ctx}");

    // No preferences: the guide still says how to look them up later.
    e.ok(&["prefs", "clear", "--global"]);
    e.ok(&["prefs", "clear"]);
    let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", "none", "--agent", "claude", "--prompt", "@print HI"]);
    let guide = guide_of(&e, "claude", &e.invocation_for("claude", &t.id));
    assert!(guide.contains("User preferences: none set on this machine") && !guide.contains("GLOBAL_PREF"), "[inject/none] {guide}");

    // The files are independent of the daemon: a reload keeps them and new tasks still get them.
    e.ok(&["prefs", "append", "AFTER_RELOAD_PREF"]);
    e.ok(&["reload"]);
    let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", "after", "--agent", "claude", "--prompt", "@print HI"]);
    let guide = guide_of(&e, "claude", &e.invocation_for("claude", &t.id));
    assert!(guide.contains("AFTER_RELOAD_PREF"), "[inject/reload] {guide}");
}

pub fn oversized_preferences_are_cut_with_a_note() {
    let e = E2e::new("prefs-big");
    let mut big = String::new();
    let mut i = 0;
    while big.len() < 20 * 1024 {
        big.push_str(&format!("- line {i:05} of a very long preferences file\n"));
        i += 1;
    }
    big.push_str("- TAIL_MARKER\n");
    let out = write_stdin(&e, &["prefs", "set", "--global", "-"], &big);
    assert_eq!(out.code, Some(0), "[big/set] {out:?}");
    assert!(out.stderr.contains("over the 8 KiB"), "[big/warn] set warns about the limit: {out:?}");
    assert!(e.ok(&["prefs", "show", "--global"]).contains("over the 8 KiB guide limit"), "[big/show]");
    let j: Value = serde_json::from_str(&e.ok(&["prefs", "show", "--global", "--json"])).unwrap();
    assert_eq!(j["layers"][0]["over_limit"], true, "[big/json]");

    let (g, s) = e.group_new("big", None, &["/bin/sh"]);
    let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", "c", "--agent", "claude", "--prompt", "@print HI"]);
    let guide = guide_of(&e, "claude", &e.invocation_for("claude", &t.id));
    assert!(guide.contains("- line 00000 of") && !guide.contains("TAIL_MARKER"), "[big/cut] beginning kept, tail cut");
    assert!(guide.contains("[… cut at 8 KiB: run `agstew prefs show` for the rest]"), "[big/note]");
    let start = guide.find("<<< user preferences: global").unwrap();
    let end = guide.find("<<< end of user preferences >>>").unwrap();
    assert!(end - start < 8 * 1024 + 300, "[big/size] the injected part stays near the limit ({} bytes)", end - start);
    // Every injected line is a whole line of the file (cut at a line end).
    let body = &guide[start..end];
    assert!(body.lines().all(|l| !l.starts_with("- line") || l.ends_with("preferences file")), "[big/line-cut]");
}
