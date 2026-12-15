use std::path::{Path, PathBuf};

pub fn default_home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

/// Optional user-level override in `$AGSTEW_SUBMIT_KEY_<AGENT_UPPER>` or `~/.agstew/submit_keys.json`.
pub fn check_user_submit_override(agent_id: &str, home_dir: &Path) -> Option<String> {
    let env_key = format!(
        "AGSTEW_SUBMIT_KEY_{}",
        agent_id.to_ascii_uppercase().replace('-', "_")
    );
    if let Ok(val) = std::env::var(&env_key) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let override_file = home_dir.join(".agstew").join("submit_keys.json");
    if let Ok(raw) = std::fs::read_to_string(override_file) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(s) = val.get(agent_id).and_then(|v| v.as_str()) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

/// Encode a human-readable key or multi-step chord specification (such as `"enter"`,
/// `"cmd+enter"`, `"super+enter"`, `"meta+enter"`, `"ctrl+enter"`, `"shift+enter"`,
/// `"ctrl+s"`, or `"ctrl+x ctrl+s"`) into one or more PTY byte frames.
///
/// Multi-frame chords (e.g. `"ctrl+x ctrl+s"`) are returned as separate `Vec<u8>` items
/// so the PTY writer transmits them with a clean inter-key gap.
pub fn encode_key_spec_to_frames(spec: &str) -> Vec<Vec<u8>> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return vec![b"\r".to_vec()];
    }

    // Comma-separated list (e.g. OpenCode `"ctrl+return,meta+return"`): pick the first chord.
    let primary_chord = trimmed
        .split(',')
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("enter");

    let steps: Vec<&str> = primary_chord.split_whitespace().collect();
    if steps.is_empty() {
        return vec![b"\r".to_vec()];
    }

    let mut frames = Vec::with_capacity(steps.len());
    for step in steps {
        frames.push(encode_single_key_combo(step));
    }
    frames
}

fn encode_single_key_combo(combo: &str) -> Vec<u8> {
    let lower = combo.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "enter" | "return" | "cr") {
        return b"\r".to_vec();
    }
    if matches!(lower.as_str(), "lf" | "newline" | "linefeed") {
        return b"\n".to_vec();
    }

    // Split by `+` or `-` (e.g. `cmd+enter`, `ctrl-enter`, `super+shift+return`)
    let tokens: Vec<&str> = lower
        .split(['+', '-'])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return b"\r".to_vec();
    }

    let key_token = *tokens.last().unwrap();
    let mut shift = false;
    let mut alt_or_meta = false;
    let mut ctrl = false;
    let mut super_cmd = false;

    for m in &tokens[..tokens.len().saturating_sub(1)] {
        match *m {
            "shift" => shift = true,
            "alt" | "opt" | "option" | "meta" => alt_or_meta = true,
            "ctrl" | "control" | "ctl" => ctrl = true,
            "cmd" | "command" | "super" | "win" | "gui" => super_cmd = true,
            _ => {}
        }
    }

    // Kitty Keyboard Protocol modifier bitmask:
    // shift = 1, alt/meta = 2, ctrl = 4, super/cmd = 8; parameter = 1 + bitmask.
    let mut mod_bits: u8 = 0;
    if shift {
        mod_bits |= 1;
    }
    if alt_or_meta {
        mod_bits |= 2;
    }
    if ctrl {
        mod_bits |= 4;
    }
    if super_cmd {
        mod_bits |= 8;
    }

    if matches!(key_token, "enter" | "return" | "cr") {
        if mod_bits == 0 {
            return b"\r".to_vec();
        }
        return format!("\x1b[13;{}u", 1 + mod_bits).into_bytes();
    }

    if key_token == "tab" {
        if mod_bits == 0 {
            return b"\t".to_vec();
        }
        if mod_bits == 1 {
            return b"\x1b[Z".to_vec();
        }
        return format!("\x1b[9;{}u", 1 + mod_bits).into_bytes();
    }

    if key_token == "space" {
        if ctrl && mod_bits == 4 {
            return vec![0x00];
        }
        if mod_bits == 0 {
            return b" ".to_vec();
        }
        return format!("\x1b[32;{}u", 1 + mod_bits).into_bytes();
    }

    if key_token.chars().count() == 1 {
        let ch = key_token.chars().next().unwrap();
        // Pure Ctrl+<ascii_letter> (e.g. `ctrl+s`, `ctrl+x`, `ctrl+j`)
        if ctrl && !shift && !alt_or_meta && !super_cmd && ch.is_ascii_lowercase() {
            return vec![(ch as u8) - b'a' + 1];
        }
        // Pure Alt+<char> without shift/ctrl/super: standard ESC prefix
        if alt_or_meta && !shift && !ctrl && !super_cmd && ch.is_ascii() {
            return vec![0x1b, ch as u8];
        }
        if mod_bits == 0 {
            return ch.to_string().into_bytes();
        }
        return format!("\x1b[{};{}u", ch as u32, 1 + mod_bits).into_bytes();
    }

    b"\r".to_vec()
}

fn rank_submit_key_portability(spec: &str) -> u8 {
    let s = spec.trim().to_ascii_lowercase();
    if matches!(s.as_str(), "enter" | "return") {
        0
    } else if s == "ctrl+enter" || s == "ctrl-enter" || s == "ctrl+return" {
        1
    } else if s.starts_with("ctrl+") && !s.contains(' ') {
        2
    } else if s.contains(' ') {
        // Multi-key chord such as `ctrl+x ctrl+s` or `ctrl+x enter`
        3
    } else if s.contains("alt") || s.contains("meta") {
        4
    } else if s.contains("shift") {
        5
    } else if s.contains("cmd") || s.contains("command") || s.contains("super") {
        6
    } else {
        7
    }
}

/// Inspect Claude Code's `~/.claude/keybindings.json` to discover the user's active submit binding
/// (for example `"cmd+enter"`, `"ctrl+enter"`, `"meta+enter"`, or fallback `"ctrl+x ctrl+s"`).
pub fn inspect_claude_submit_key(home_dir: &Path) -> String {
    if let Some(ov) = check_user_submit_override("claude", home_dir) {
        return ov;
    }

    let kb_path = home_dir.join(".claude").join("keybindings.json");
    let Ok(raw) = std::fs::read_to_string(&kb_path) else {
        return "enter".to_string();
    };
    let clean = strip_jsonc_line_comments(&raw);
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&clean) else {
        return "enter".to_string();
    };

    let mut submit_keys: Vec<String> = Vec::new();
    let mut send_now_keys: Vec<String> = Vec::new();
    let mut enter_overridden = false;
    let mut ctrl_x_s_unbound = false;

    if let Some(arr) = root.get("bindings").and_then(|b| b.as_array()) {
        for block in arr {
            let is_chat = block
                .get("context")
                .and_then(|c| c.as_str())
                .map(|c| c.eq_ignore_ascii_case("chat"))
                .unwrap_or(false);
            if !is_chat {
                continue;
            }
            if let Some(map) = block.get("bindings").and_then(|m| m.as_object()) {
                for (raw_key, action_val) in map {
                    let norm_key = raw_key.trim().to_ascii_lowercase();
                    let action_opt = action_val.as_str().map(str::trim);

                    if matches!(norm_key.as_str(), "enter" | "return")
                        && action_opt != Some("chat:submit")
                    {
                        enter_overridden = true;
                    }
                    if norm_key == "ctrl+x ctrl+s" && action_val.is_null() {
                        ctrl_x_s_unbound = true;
                    }

                    if let Some(act) = action_opt {
                        if act == "chat:submit" {
                            submit_keys.push(raw_key.trim().to_string());
                        } else if act == "chat:sendNow" || act == "chat:queueSubmit" {
                            send_now_keys.push(raw_key.trim().to_string());
                        }
                    }
                }
            }
        }
    }

    if !submit_keys.is_empty() {
        submit_keys.sort_by_key(|k| rank_submit_key_portability(k));
        return submit_keys.remove(0);
    }

    if !enter_overridden {
        return "enter".to_string();
    }

    if !send_now_keys.is_empty() {
        send_now_keys.sort_by_key(|k| rank_submit_key_portability(k));
        return send_now_keys.remove(0);
    }

    if !ctrl_x_s_unbound {
        return "ctrl+x ctrl+s".to_string();
    }

    "enter".to_string()
}

/// Inspect Antigravity CLI's `~/.gemini/antigravity-cli/keybindings.json` and `settings.json`.
pub fn inspect_agy_submit_key(home_dir: &Path) -> String {
    if let Some(ov) = check_user_submit_override("agy", home_dir) {
        return ov;
    }

    let base = home_dir.join(".gemini").join("antigravity-cli");
    let vim_mode = std::fs::read_to_string(base.join("settings.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&strip_jsonc_line_comments(&s)).ok())
        .and_then(|v| {
            v.get("editorMode")
                .and_then(|m| m.as_str())
                .map(|m| m.eq_ignore_ascii_case("vim"))
        })
        .unwrap_or(false);

    let kb_path = base.join("keybindings.json");
    if let Ok(raw) = std::fs::read_to_string(&kb_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&strip_jsonc_line_comments(&raw))
        {
            if let Some(obj) = val.as_object() {
                // `cli.enter` is the action the real agy binds its submit key to ("Submits your
                // prompt"; Enter by default). A user who moves it (e.g. to `alt+enter` / `ctrl+s`,
                // with Enter rebound to `prompt.insert_newline`) only gets a newline from a bare
                // Enter. The other names are kept for older or hand-written files.
                let candidate_actions: &[&str] = if vim_mode {
                    &["vim.insert.submit", "cli.enter", "chat.submit", "cli.submit", "submit"]
                } else {
                    &["cli.enter", "chat.submit", "cli.submit", "submit"]
                };
                for act in candidate_actions {
                    if let Some(entry) = obj.get(*act) {
                        if let Some(s) = entry.as_str() {
                            if !s.trim().is_empty() {
                                return s.trim().to_string();
                            }
                        } else if let Some(arr) = entry.as_array() {
                            let mut specs: Vec<String> = arr
                                .iter()
                                .filter_map(|x| x.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            if !specs.is_empty() {
                                specs.sort_by_key(|k| rank_submit_key_portability(k));
                                return specs.remove(0);
                            }
                        }
                    }
                }
            }
        }
    }

    "enter".to_string()
}

/// Inspect OpenAI Codex CLI's `~/.codex/config.toml` (`[tui.keymap.composer]` `submit = "..."`).
pub fn inspect_codex_submit_key(home_dir: &Path) -> String {
    if let Some(ov) = check_user_submit_override("codex", home_dir) {
        return ov;
    }

    let cfg_path = home_dir.join(".codex").join("config.toml");
    let Ok(raw) = std::fs::read_to_string(&cfg_path) else {
        return "enter".to_string();
    };

    let mut in_submit_section = false;
    for line in raw.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let sec = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            in_submit_section = matches!(
                sec.as_str(),
                "tui.keymap.composer" | "tui.keymap.chat" | "tui.keymap"
            );
            continue;
        }
        if in_submit_section {
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == "submit" {
                    let val = v.trim();
                    if let Some(quoted) = extract_first_quoted_string(val) {
                        if !quoted.trim().is_empty() {
                            return quoted.trim().to_string();
                        }
                    }
                }
            }
        }
    }

    "enter".to_string()
}

/// Inspect OpenCode's `~/.config/opencode/tui.json` or `tui.jsonc` (`keybinds.input_submit`).
pub fn inspect_opencode_submit_key(home_dir: &Path) -> String {
    if let Some(ov) = check_user_submit_override("opencode", home_dir) {
        return ov;
    }

    let dir = home_dir.join(".config").join("opencode");
    for filename in ["tui.json", "tui.jsonc", "opencode.json", "opencode.jsonc"] {
        let path = dir.join(filename);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let clean = strip_jsonc_line_comments(&raw);
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&clean) else {
            continue;
        };
        if let Some(submit_str) = val
            .get("keybinds")
            .and_then(|kb| kb.get("input_submit"))
            .and_then(|v| v.as_str())
        {
            if let Some(first) = submit_str
                .split(',')
                .map(str::trim)
                .find(|s| !s.is_empty())
            {
                return first.to_string();
            }
        }
    }

    "enter".to_string()
}

fn extract_first_quoted_string(raw: &str) -> Option<String> {
    for quote in ['"', '\''] {
        if let Some(start) = raw.find(quote) {
            let rest = &raw[start + 1..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

fn strip_jsonc_line_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.lines() {
        let mut in_str = false;
        let mut escaped = false;
        let mut prev_slash = false;
        let mut cut_idx = None;
        for (idx, ch) in line.char_indices() {
            if in_str {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_str = false;
                }
                prev_slash = false;
            } else if ch == '"' {
                in_str = true;
                prev_slash = false;
            } else if ch == '/' {
                if prev_slash {
                    cut_idx = Some(idx - 1);
                    break;
                }
                prev_slash = true;
            } else {
                prev_slash = false;
            }
        }
        let slice = match cut_idx {
            Some(i) => &line[..i],
            None => line,
        };
        out.push_str(slice);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_cmd_ctrl_meta_shift_enter_and_chords_via_kitty_csi_u() {
        assert_eq!(encode_key_spec_to_frames("enter"), vec![b"\r".to_vec()]);
        assert_eq!(
            encode_key_spec_to_frames("cmd+enter"),
            vec![b"\x1b[13;9u".to_vec()]
        );
        assert_eq!(
            encode_key_spec_to_frames("super+return"),
            vec![b"\x1b[13;9u".to_vec()]
        );
        assert_eq!(
            encode_key_spec_to_frames("ctrl+enter"),
            vec![b"\x1b[13;5u".to_vec()]
        );
        assert_eq!(
            encode_key_spec_to_frames("meta+enter"),
            vec![b"\x1b[13;3u".to_vec()]
        );
        assert_eq!(
            encode_key_spec_to_frames("shift+enter"),
            vec![b"\x1b[13;2u".to_vec()]
        );
        assert_eq!(
            encode_key_spec_to_frames("ctrl+x ctrl+s"),
            vec![vec![0x18], vec![0x13]]
        );
    }

    #[test]
    fn detects_custom_submit_keys_across_claude_codex_opencode_and_agy() {
        let tmp = std::path::PathBuf::from("/tmp").join(format!(
            "agstew-submit-key-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);

        // 1. Claude Code with `cmd+enter` as `chat:submit` and `enter` as `chat:newline`
        std::fs::create_dir_all(tmp.join(".claude")).unwrap();
        std::fs::write(
            tmp.join(".claude/keybindings.json"),
            r#"{
              "$docs": "https://code.claude.com/docs/en/keybindings",
              "bindings": [
                {
                  "context": "Chat",
                  "bindings": {
                    "enter": "chat:newline",
                    "cmd+enter": "chat:submit"
                  }
                }
              ]
            }"#,
        )
        .unwrap();
        assert_eq!(inspect_claude_submit_key(&tmp), "cmd+enter");
        assert_eq!(
            encode_key_spec_to_frames(&inspect_claude_submit_key(&tmp)),
            vec![b"\x1b[13;9u".to_vec()]
        );

        // 2. Codex CLI with `ctrl-enter`
        std::fs::create_dir_all(tmp.join(".codex")).unwrap();
        std::fs::write(
            tmp.join(".codex/config.toml"),
            "[tui.keymap.composer]\nsubmit = \"ctrl-enter\"\n",
        )
        .unwrap();
        assert_eq!(inspect_codex_submit_key(&tmp), "ctrl-enter");
        assert_eq!(
            encode_key_spec_to_frames(&inspect_codex_submit_key(&tmp)),
            vec![b"\x1b[13;5u".to_vec()]
        );

        // 3. OpenCode with `tui.jsonc` comments
        std::fs::create_dir_all(tmp.join(".config/opencode")).unwrap();
        std::fs::write(
            tmp.join(".config/opencode/tui.jsonc"),
            "// comment\n{\n  \"keybinds\": { \"input_submit\": \"meta+return,ctrl+return\" }\n}\n",
        )
        .unwrap();
        assert_eq!(inspect_opencode_submit_key(&tmp), "meta+return");

        // 4. Antigravity `agy` in vim mode
        std::fs::create_dir_all(tmp.join(".gemini/antigravity-cli")).unwrap();
        std::fs::write(
            tmp.join(".gemini/antigravity-cli/settings.json"),
            r#"{"editorMode":"vim"}"#,
        )
        .unwrap();
        std::fs::write(
            tmp.join(".gemini/antigravity-cli/keybindings.json"),
            r#"{"vim.insert.submit":["ctrl+s","ctrl+enter"]}"#,
        )
        .unwrap();
        assert_eq!(inspect_agy_submit_key(&tmp), "ctrl+enter");

        // 5. `agy` with Enter rebound to newline: the submit key is whatever `cli.enter` holds.
        std::fs::write(tmp.join(".gemini/antigravity-cli/settings.json"), "{}").unwrap();
        std::fs::write(
            tmp.join(".gemini/antigravity-cli/keybindings.json"),
            r#"{"cli.enter":["alt+enter","ctrl+s"],"prompt.insert_newline":["enter","shift+enter","ctrl+j"],"vim.insert.submit":["alt+enter"]}"#,
        )
        .unwrap();
        assert_eq!(inspect_agy_submit_key(&tmp), "ctrl+s");
        assert_eq!(encode_key_spec_to_frames("ctrl+s"), vec![vec![0x13]]);
        // Only alt+enter bound: sent as CSI-u.
        std::fs::write(
            tmp.join(".gemini/antigravity-cli/keybindings.json"),
            r#"{"cli.enter":["alt+enter"],"prompt.insert_newline":["enter"]}"#,
        )
        .unwrap();
        assert_eq!(inspect_agy_submit_key(&tmp), "alt+enter");
        assert_eq!(
            encode_key_spec_to_frames(&inspect_agy_submit_key(&tmp)),
            vec![b"\x1b[13;3u".to_vec()]
        );
        // agy's own default file keeps Enter on `cli.enter`.
        std::fs::write(
            tmp.join(".gemini/antigravity-cli/keybindings.json"),
            r#"{"cli.enter":["enter"],"prompt.insert_newline":["shift+enter","ctrl+j"]}"#,
        )
        .unwrap();
        assert_eq!(inspect_agy_submit_key(&tmp), "enter");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
