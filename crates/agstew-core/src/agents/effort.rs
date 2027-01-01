//! Dynamic discovery of per-agent reasoning-effort flags and allowed levels by probing the
//! installed CLI's `--help` output (cached per resolved binary path, never hardcoded).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Effort-related CLI capabilities discovered from an agent binary's `--help` output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EffortCapabilities {
    /// Dedicated effort/variant CLI flag advertised in `--help` (e.g. `"--effort"` or `"--variant"`).
    pub effort_flag: Option<String>,
    /// Whether `--help` advertises a `-c` / `--config` flag (used by Codex for
    /// `model_reasoning_effort=...` when interactive `--effort` is not present).
    pub has_config_flag: bool,
    /// Effort level names extracted from the effort flag's help description (e.g.
    /// `["low", "medium", "high", "xhigh", "max"]`). Empty if not listed or not parseable.
    pub levels: Vec<String>,
}

/// Result of probing a binary on `PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// Binary was found and its `--help` output was parsed.
    Probed(EffortCapabilities),
    /// Binary was not installed, timed out, or failed to produce `--help` output.
    Unavailable,
}

static PROBE_CACHE: OnceLock<Mutex<HashMap<PathBuf, ProbeOutcome>>> = OnceLock::new();

const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

/// Probe `binary_name` on the current `PATH` (skipping agstew's own `shims` dir), caching by
/// resolved executable path. Never panics or hangs; returns [`ProbeOutcome::Unavailable`] on any
/// error.
pub fn probe_agent_effort(binary_name: &str) -> ProbeOutcome {
    let agstew_exe = std::env::current_exe().ok();
    let Ok(real_bin) = crate::shims::resolve_real_binary(binary_name, agstew_exe.as_deref()) else {
        return ProbeOutcome::Unavailable;
    };
    probe_binary_cached(&real_bin)
}

/// Probe a specific executable path, caching the result by path.
pub fn probe_binary_cached(bin_path: &Path) -> ProbeOutcome {
    let cache = PROBE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(bin_path) {
            return hit.clone();
        }
    }
    let outcome = probe_binary_uncached(bin_path);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(bin_path.to_path_buf(), outcome.clone());
    }
    outcome
}

/// Run `<bin_path> --help` with a bounded timeout and parse its output.
pub fn probe_binary_uncached(bin_path: &Path) -> ProbeOutcome {
    let mut cmd = Command::new(bin_path);
    cmd.arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Strip agstew session env vars so capability probes never look like an in-pane agent session
    // to hooks or wrappers.
    for key in [
        agstew_proto::ENV_TASK_ID,
        agstew_proto::ENV_GROUP_ID,
        agstew_proto::ENV_PARENT_ID,
        agstew_proto::ENV_ROLE,
        agstew_proto::ENV_SOCKET,
    ] {
        cmd.env_remove(key);
    }
    let Ok(mut child) = cmd.spawn() else {
        return ProbeOutcome::Unavailable;
    };

    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return ProbeOutcome::Unavailable;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return ProbeOutcome::Unavailable;
            }
        }
    }

    let Ok(out) = child.wait_with_output() else {
        return ProbeOutcome::Unavailable;
    };
    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.stderr.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&out.stderr));
    }
    if combined.trim().is_empty() {
        return ProbeOutcome::Unavailable;
    }
    ProbeOutcome::Probed(parse_effort_capabilities(&combined))
}

/// Pure parser for `--help` output across CLI styles (Commander, Go `flag`, clap, yargs).
pub fn parse_effort_capabilities(help: &str) -> EffortCapabilities {
    let mut caps = EffortCapabilities::default();
    let lines: Vec<&str> = help.lines().collect();

    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        if is_config_option_line(trimmed) {
            caps.has_config_flag = true;
        }
        if caps.effort_flag.is_none() {
            if let Some(flag) = detect_effort_flag_line(trimmed) {
                let block = collect_option_block(&lines, i);
                // `--variant` only counts as an effort flag if its description mentions
                // effort/reasoning/thinking (avoids false positives on unrelated `--variant` flags).
                let lower = block.to_ascii_lowercase();
                let valid = flag == "--effort"
                    || lower.contains("effort")
                    || lower.contains("reasoning")
                    || lower.contains("thinking");
                if valid {
                    caps.effort_flag = Some(flag.to_string());
                    caps.levels = extract_level_list(&block);
                }
            }
        }
        i += 1;
    }

    caps
}

fn is_config_option_line(trimmed: &str) -> bool {
    if trimmed.starts_with("-c,") || trimmed.starts_with("-c ") || trimmed.starts_with("--config") {
        let rest = trimmed.trim_start_matches("-c").trim_start_matches(',').trim_start();
        return rest.starts_with("--config") || trimmed.starts_with("--config");
    }
    false
}

fn detect_effort_flag_line(trimmed: &str) -> Option<&'static str> {
    for flag in ["--effort", "--variant"] {
        if let Some(rest) = trimmed.strip_prefix(flag) {
            if rest.is_empty()
                || rest.starts_with(' ')
                || rest.starts_with('\t')
                || rest.starts_with('=')
                || rest.starts_with('<')
                || rest.starts_with('[')
                || rest.starts_with(',')
            {
                return Some(flag);
            }
        }
    }
    None
}

/// Join an option line and its indented continuation lines into a single description string.
fn collect_option_block(lines: &[&str], start: usize) -> String {
    let mut block = lines[start].trim().to_string();
    let start_indent = leading_spaces(lines[start]);
    for line in &lines[start + 1..] {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        // A new option line (starts with `-`) at similar or smaller indent ends this option's block.
        if trimmed.starts_with('-') && leading_spaces(line) <= start_indent + 4 {
            break;
        }
        // A section header (non-indented, ends with `:`) ends this block.
        if leading_spaces(line) <= start_indent && trimmed.ends_with(':') {
            break;
        }
        block.push(' ');
        block.push_str(trimmed);
    }
    block
}

fn leading_spaces(s: &str) -> usize {
    s.bytes().take_while(|b| *b == b' ' || *b == b'\t').count()
}

/// Extract a list of effort level tokens from parenthesized/bracketed enumerations in an option
/// description, e.g.:
/// - `(low, medium, high, xhigh, max)` (Claude Code)
/// - `(none|low|medium|high|xhigh|max)` (Antigravity CLI)
/// - `[possible values: low, medium, high]` (clap)
/// - `(choices: "low", "medium", "high")` (commander/yargs)
fn extract_level_list(block: &str) -> Vec<String> {
    // Check both `(...)` and `[...]` segments in order; return the first valid enumeration.
    for (open, close) in [('(', ')'), ('[', ']')] {
        let mut rest = block;
        while let Some(start) = rest.find(open) {
            let after_open = &rest[start + 1..];
            let Some(end) = after_open.find(close) else {
                break;
            };
            let inner = &after_open[..end];
            if let Some(levels) = parse_enumeration(inner) {
                return levels;
            }
            rest = &after_open[end + 1..];
        }
    }
    Vec::new()
}

fn parse_enumeration(inner: &str) -> Option<Vec<String>> {
    let body = inner.trim();
    // Strip known prefixes like "possible values:" or "choices:" or "e.g.," / "e.g."
    let body = strip_enum_prefix(body);

    // Must use `,` or `|` as delimiter.
    let sep = if body.contains('|') {
        '|'
    } else if body.contains(',') {
        ','
    } else {
        return None;
    };

    let mut tokens = Vec::new();
    for raw in body.split(sep) {
        let tok = raw.trim().trim_matches('"').trim_matches('\'').trim();
        if tok.is_empty() {
            return None;
        }
        // Reject multi-word phrases (like "for example" or "default: auto") and non-identifier tokens.
        if !is_level_token(tok) {
            return None;
        }
        if !tokens.iter().any(|existing: &String| existing == tok) {
            tokens.push(tok.to_string());
        }
    }

    (tokens.len() >= 2).then_some(tokens)
}

fn strip_enum_prefix(s: &str) -> &str {
    let lower = s.to_ascii_lowercase();
    for prefix in ["possible values:", "choices:", "values:", "e.g.,", "e.g."] {
        if lower.starts_with(prefix) {
            return s[prefix.len()..].trim();
        }
    }
    s
}

fn is_level_token(tok: &str) -> bool {
    if tok.is_empty() || tok.len() > 16 {
        return false;
    }
    let mut chars = tok.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Format the Steward guide rule instructing Main to pick `--model` and `--effort` by task
/// complexity, dynamically listing capabilities discovered from installed built-in agent CLIs.
pub fn render_steward_model_effort_rule() -> String {
    let mut discovered: Vec<String> = Vec::new();
    for (id, bin) in [
        ("claude", "claude"),
        ("agy", "agy"),
        ("codex", "codex"),
        ("opencode", "opencode"),
    ] {
        if let ProbeOutcome::Probed(caps) = probe_agent_effort(bin) {
            if let Some(ref flag) = caps.effort_flag {
                if !caps.levels.is_empty() {
                    discovered.push(format!("{id}: {flag} ({})", caps.levels.join("|")));
                } else {
                    discovered.push(format!("{id}: {flag}"));
                }
            } else if id == "codex" && caps.has_config_flag {
                discovered.push("codex: --effort (mapped to -c model_reasoning_effort)".to_string());
            } else {
                discovered.push(format!("{id}: --model only (no interactive effort flag)"));
            }
        }
    }

    let caps_suffix = if discovered.is_empty() {
        " Run `<agent> --help` if unsure which model or effort values an agent accepts.".to_string()
    } else {
        format!(" Installed agents: {}.", discovered.join("; "))
    };

    format!(
        "Model & effort sizing: choose `--model <model>` and `--effort <level>` to match each \
         subtask's complexity (omit either flag to keep the agent's default). Simple/mechanical \
         work (lookups, formatting, single-file edits, running checks): use a lightweight/fast \
         model and low effort. Standard implementation, refactoring, or debugging: use a balanced \
         model and medium effort. Complex architecture, subtle bugs, or deep multi-file \
         design/review: use a strong model and high (or the agent's highest supported) effort.{caps_suffix}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_help_effort_levels() {
        let sample = "\
Options:
  --effort <level>                      Effort level for the current session
                                        (low, medium, high, xhigh, max)
  --model <model>                       Model for the current session
";
        let caps = parse_effort_capabilities(sample);
        assert_eq!(caps.effort_flag.as_deref(), Some("--effort"));
        assert_eq!(caps.levels, vec!["low", "medium", "high", "xhigh", "max"]);
    }

    #[test]
    fn parses_agy_help_effort_levels() {
        let sample = "\
Usage of agy-raw:
  --effort                        Reasoning effort for the current CLI session (none|low|medium|high|xhigh|max)
  --model                         Model for the current CLI session
";
        let caps = parse_effort_capabilities(sample);
        assert_eq!(caps.effort_flag.as_deref(), Some("--effort"));
        assert_eq!(
            caps.levels,
            vec!["none", "low", "medium", "high", "xhigh", "max"]
        );
    }

    #[test]
    fn parses_codex_interactive_help_without_effort_flag() {
        let sample = "\
Options:
  -c, --config <key=value>
          Deprecated. Override a legacy configuration key.
  -m, --model <MODEL>
          Model the agent should use
";
        let caps = parse_effort_capabilities(sample);
        assert_eq!(caps.effort_flag, None);
        assert!(caps.has_config_flag);
        assert!(caps.levels.is_empty());
    }

    #[test]
    fn parses_opencode_interactive_help_without_effort_flag() {
        let sample = "\
Options:
  -m, --model         model to use in the format of provider/model  [string]
      --prompt        prompt to use                                 [string]
";
        let caps = parse_effort_capabilities(sample);
        assert_eq!(caps.effort_flag, None);
        assert!(!caps.has_config_flag);
        assert!(caps.levels.is_empty());
    }

    #[test]
    fn parses_opencode_run_style_variant_flag() {
        let sample = "\
Options:
      --variant      model variant (provider-specific reasoning effort, e.g., high, max, minimal)
";
        let caps = parse_effort_capabilities(sample);
        assert_eq!(caps.effort_flag.as_deref(), Some("--variant"));
        // "provider-specific reasoning effort, e.g., high, max, minimal" has prose before the
        // values so we don't misparse prose words as levels.
        assert!(caps.levels.is_empty());
    }

    #[test]
    fn parses_clap_possible_values_syntax() {
        let sample = "\
Options:
      --effort <LEVEL>
          Reasoning effort
          [possible values: low, medium, high]
";
        let caps = parse_effort_capabilities(sample);
        assert_eq!(caps.effort_flag.as_deref(), Some("--effort"));
        assert_eq!(caps.levels, vec!["low", "medium", "high"]);
    }

    #[test]
    fn probes_fake_binary_and_caches_by_path() {
        let dir = std::env::temp_dir().join(format!("agstew-effort-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-agent");
        std::fs::write(
            &bin,
            "#!/bin/sh\necho '  --effort <level>  Thinking effort (minimal|low|high)'\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let res = probe_binary_cached(&bin);
        assert_eq!(
            res,
            ProbeOutcome::Probed(EffortCapabilities {
                effort_flag: Some("--effort".into()),
                has_config_flag: false,
                levels: vec!["minimal".into(), "low".into(), "high".into()],
            })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
