//! `agstew plugin …` and what an enabled plugin changes outside the TUI: the guide agents get
//! (`[[guide]]`), `agstew <command>` (`[[command]]`), the daemon's `screen.match` rules (and its
//! rescan after every change), and how bad manifests are refused or reported.
//! The TUI side (pictures in panes) is in `tui::plugin_markers_draw_inline_images_that_follow_the_text`.

use crate::support::{runner::Test, write_plugin, E2e};
use crate::tui::{demo_helper, DEMO_PLUGIN};
use agstew_proto::{RpcRequest, RpcResponse};

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "plugins";
        install_enable_guide_command_and_remove,
        incompatible_or_broken_plugins_are_refused_and_listed,
    ]
}

/// `agstew context --agent <a>` as task `task` of group `group` (worker unless `parent` is None).
fn context(e: &E2e, agent: &str, group: &str, task: &str, parent: Option<&str>) -> String {
    let mut c = e.cmd();
    c.env("AGSTEW_GROUP_ID", group)
        .env("AGSTEW_TASK_ID", task)
        .env("AGSTEW_ROLE", if parent.is_some() { "worker" } else { "steward" });
    if let Some(p) = parent {
        c.env("AGSTEW_PARENT_ID", p);
    }
    let out = c.args(["context", "--agent", agent]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn daemon_rules(e: &E2e) -> (u64, usize, Vec<String>) {
    match e.rpc(RpcRequest::GetPlugins) {
        RpcResponse::Plugins { rev, screen_match, problems } => (rev, screen_match.len(), problems),
        other => panic!("unexpected {other:?}"),
    }
}

pub fn install_enable_guide_command_and_remove() {
    let e = E2e::new("plugins-lifecycle");
    let (g, s) = e.group_new("plugins", None, &["/bin/sh"]);
    let png = e.project.join("pic.png");
    let log = e.root.join("transform.log");
    let src = write_plugin(&e, "demo", DEMO_PLUGIN, &demo_helper(&png, &log));

    assert!(e.ok(&["plugin", "list"]).contains("No plugins installed"));
    let (rev0, n, _) = daemon_rules(&e);
    assert_eq!(n, 0);

    // Installed disabled: its declarations are shown, nothing is used yet.
    let out = e.ok(&["plugin", "install", src.to_str().unwrap()]);
    assert!(out.contains("Installed demo 0.2.0"), "{out}");
    assert!(out.contains("screen.match") && out.contains("bin/helper transform"), "{out}");
    assert!(out.contains("unknown mount point `sidebar`"), "{out}");
    assert!(out.contains("agstew plugin enable demo"), "{out}");
    let installed = e.home.join(".agstew/plugins/demo");
    assert!(installed.join("plugin.toml").is_file() && installed.join("bin/helper").is_file());
    assert!(!context(&e, "claude", &g, "g1.t9", Some(&s)).contains("DEMO-GUIDE"));
    assert!(e.fails(&["demo-cmd"]).contains("plugin `demo` declares it but is not enabled"));
    assert_eq!(daemon_rules(&e).1, 0);

    // Enabled: the declarations are printed again, the daemon rescans.
    let out = e.ok(&["plugin", "enable", "demo"]);
    assert!(out.contains("Enabled demo") && out.contains("without a sandbox"), "{out}");
    let (rev1, n, problems) = daemon_rules(&e);
    assert_eq!(n, 1);
    assert!(rev1 > rev0);
    assert!(problems.iter().any(|p| p.contains("sidebar")), "{problems:?}");
    let list = e.ok(&["plugin", "list"]);
    assert!(list.contains("demo 0.2.0 [enabled] e2e plugin"), "{list}");
    let json: serde_json::Value = serde_json::from_str(&e.ok(&["plugin", "list", "--json"])).unwrap();
    assert_eq!(json[0]["enabled"], true);

    // Guide: only for the roles / agents it names.
    let worker = context(&e, "claude", &g, "g1.t9", Some(&s));
    assert!(worker.contains("<<< plugin demo") && worker.contains("DEMO-GUIDE"), "{worker}");
    assert!(!context(&e, "claude", &g, &s, None).contains("DEMO-GUIDE"), "steward got it");
    assert!(!context(&e, "codex", &g, "g1.t9", Some(&s)).contains("DEMO-GUIDE"), "codex got it");

    // Command: arguments forwarded, exit status kept.
    let out = e.run(&["demo-cmd", "a", "b c"]);
    assert_eq!(out.code, Some(7), "{out:?}");
    assert!(out.stdout.contains("demo-cmd args: a b c plugin=demo"), "{out:?}");
    assert!(e.fails(&["no-such-cmd"]).contains("unrecognized subcommand 'no-such-cmd'"));

    // Disabled, then removed.
    e.ok(&["plugin", "disable", "demo"]);
    assert_eq!(daemon_rules(&e).1, 0);
    assert!(e.ok(&["plugin", "list"]).contains("[disabled]"));
    e.ok(&["plugin", "remove", "demo"]);
    assert!(!installed.exists());
    assert!(e.fails(&["plugin", "enable", "demo"]).contains("not installed"));
}

pub fn incompatible_or_broken_plugins_are_refused_and_listed() {
    let e = E2e::new("plugins-refused");
    let (g, s) = e.group_new("p", None, &["/bin/sh"]);
    // A newer plugin API: refused at install.
    let future = write_plugin(&e, "future", "name = \"future\"\napi = 2\n", "exit 0");
    let err = e.fails(&["plugin", "install", future.to_str().unwrap()]);
    assert!(err.contains("plugin api 2 is not supported") && err.contains("update agstew"), "{err}");
    // A helper the manifest names but the directory lacks.
    let missing = write_plugin(&e, "nohelper", "name = \"nohelper\"\napi = 1\n[[command]]\nname = \"nh\"\nexec = \"bin/absent\"\n", "exit 0");
    assert!(e.fails(&["plugin", "install", missing.to_str().unwrap()]).contains("missing"));
    // A copy put there by hand is listed with the reason and cannot be enabled.
    let dest = e.home.join(".agstew/plugins/future");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("plugin.toml"), "name = \"future\"\napi = 2\n").unwrap();
    let list = e.ok(&["plugin", "list"]);
    assert!(list.contains("future - [not loadable]") && list.contains("plugin api 2"), "{list}");
    assert!(e.fails(&["plugin", "enable", "future"]).contains("cannot be enabled"));
    // Bad regex / unknown action: that declaration is ignored, the rest loads.
    let partial = write_plugin(
        &e,
        "partial",
        "name = \"partial\"\napi = 1\n[[screen.match]]\nregex = '('\naction = \"image\"\n[[screen.match]]\nregex = 'x'\naction = \"beep\"\n[[guide]]\ntext = \"PARTIAL-GUIDE\"\n",
        "exit 0",
    );
    let out = e.ok(&["plugin", "install", partial.to_str().unwrap(), "--enable"]);
    assert!(out.contains("bad regex") && out.contains("unknown action `beep`"), "{out}");
    let (_, n, _) = daemon_rules(&e);
    assert_eq!(n, 0);
    assert!(context(&e, "claude", &g, &s, None).contains("PARTIAL-GUIDE"));
}
