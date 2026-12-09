//! Input actions for driving a headless TUI (`agstew screenshot ACTION...`).
//!
//! One action per shell argument (or per line of a `--script` file, `#` comments allowed):
//!
//! | action                   | meaning                                                        |
//! |--------------------------|----------------------------------------------------------------|
//! | `key:C-b c`              | key presses, space separated (`C-` Ctrl, `M-`/`A-` Alt, `S-` Shift, `D-` Super/Cmd) |
//! | `type:hello world`       | type the text, one key press per character                     |
//! | `click:X,Y` / `click:@T` | left click a cell (0-based column,row) or the first cell of text `T` |
//! | `rclick:…`               | right click                                                    |
//! | `drag:FROM->TO`          | left-button drag, each end `X,Y` or `@text`                    |
//! | `scroll-up:…` / `scroll-down:…` | mouse wheel at a cell                                  |
//! | `resize:WxH`             | resize the virtual terminal                                    |
//! | `wait:T`                 | wait until text `T` is on screen (re-rendering as the daemon changes) |
//! | `wait-gone:T`            | wait until text `T` is no longer on screen                     |
//!
//! Key names: a single character, `Enter`, `Esc`, `Tab`, `BackTab`, `Backspace`, `Delete`,
//! `Insert`, `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `PageUp`/`PgUp`,
//! `PageDown`/`PgDn`, `Space`, `F1`..`F12`. An upper-case letter implies Shift.

use crossterm::event::{KeyCode, KeyModifiers};

/// Where a mouse action lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A cell: 0-based (column, row).
    At(u16, u16),
    /// The first cell of the first occurrence of this text on screen.
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Keys(Vec<(KeyCode, KeyModifiers)>),
    Type(String),
    Click(Target),
    RightClick(Target),
    Drag(Target, Target),
    Scroll { up: bool, at: Target },
    Resize(u16, u16),
    Wait(String),
    WaitGone(String),
}

impl Action {
    /// Whether running the action can send anything to the daemon (input, layout changes…).
    /// Waits and resizing the virtual terminal only observe.
    pub fn is_input(&self) -> bool {
        !matches!(
            self,
            Action::Resize(..) | Action::Wait(_) | Action::WaitGone(_)
        )
    }
}

fn parse_target(s: &str) -> Result<Target, String> {
    if let Some(text) = s.strip_prefix('@') {
        if text.is_empty() {
            return Err("empty text target after '@'".into());
        }
        return Ok(Target::Text(text.to_string()));
    }
    let (x, y) = s
        .split_once(',')
        .ok_or_else(|| format!("bad target {s:?}: expected X,Y or @text"))?;
    let num = |v: &str| {
        v.trim()
            .parse::<u16>()
            .map_err(|_| format!("bad target {s:?}: expected X,Y or @text"))
    };
    Ok(Target::At(num(x)?, num(y)?))
}

/// Parse one key spec such as `C-b`, `S-Tab`, `M-Enter`, `q`, `F5`.
pub fn parse_key(spec: &str) -> Result<(KeyCode, KeyModifiers), String> {
    let mut mods = KeyModifiers::NONE;
    let mut rest = spec;
    while let Some((m, tail)) = rest.split_once('-') {
        if tail.is_empty() {
            break; // `-` itself, or `C--`
        }
        let flag = match m {
            "C" => KeyModifiers::CONTROL,
            "M" | "A" => KeyModifiers::ALT,
            "S" => KeyModifiers::SHIFT,
            "D" => KeyModifiers::SUPER,
            _ => break,
        };
        mods |= flag;
        rest = tail;
    }
    let code = match rest {
        "Enter" | "Return" => KeyCode::Enter,
        "Esc" | "Escape" => KeyCode::Esc,
        "Tab" if mods.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
        "Tab" => KeyCode::Tab,
        "BackTab" => {
            mods |= KeyModifiers::SHIFT;
            KeyCode::BackTab
        }
        "Backspace" | "BS" => KeyCode::Backspace,
        "Delete" | "Del" => KeyCode::Delete,
        "Insert" => KeyCode::Insert,
        "Up" => KeyCode::Up,
        "Down" => KeyCode::Down,
        "Left" => KeyCode::Left,
        "Right" => KeyCode::Right,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        "PageUp" | "PgUp" => KeyCode::PageUp,
        "PageDown" | "PgDn" => KeyCode::PageDown,
        "Space" => KeyCode::Char(' '),
        f if f.len() >= 2 && f.starts_with('F') && f[1..].chars().all(|c| c.is_ascii_digit()) => {
            let n: u8 = f[1..].parse().map_err(|_| format!("bad key {spec:?}"))?;
            if !(1..=12).contains(&n) {
                return Err(format!("bad key {spec:?}: F1..F12"));
            }
            KeyCode::F(n)
        }
        c if c.chars().count() == 1 => {
            let ch = c.chars().next().unwrap_or(' ');
            if ch.is_ascii_uppercase() {
                mods |= KeyModifiers::SHIFT;
            }
            KeyCode::Char(ch)
        }
        _ => return Err(format!("unknown key {spec:?}")),
    };
    Ok((code, mods))
}

/// Parse one action argument (see the module docs for the syntax).
pub fn parse_action(arg: &str) -> Result<Action, String> {
    let (verb, rest) = arg.split_once(':').ok_or_else(|| {
        format!("bad action {arg:?}: expected VERB:ARGS (e.g. key:C-b, wait:Text)")
    })?;
    let need = |what: &str| -> Result<&str, String> {
        if rest.is_empty() {
            Err(format!("bad action {arg:?}: missing {what}"))
        } else {
            Ok(rest)
        }
    };
    Ok(match verb {
        "key" | "keys" => Action::Keys(
            need("key")?
                .split_whitespace()
                .map(parse_key)
                .collect::<Result<_, _>>()?,
        ),
        "type" => Action::Type(need("text")?.to_string()),
        "click" => Action::Click(parse_target(need("target")?)?),
        "rclick" | "right-click" => Action::RightClick(parse_target(need("target")?)?),
        "drag" => {
            let (a, b) = need("FROM->TO")?
                .split_once("->")
                .ok_or_else(|| format!("bad action {arg:?}: expected drag:FROM->TO"))?;
            Action::Drag(parse_target(a)?, parse_target(b)?)
        }
        "scroll-up" => Action::Scroll { up: true, at: parse_target(need("target")?)? },
        "scroll-down" => Action::Scroll { up: false, at: parse_target(need("target")?)? },
        "resize" => {
            let (w, h) = need("WxH")?
                .split_once(['x', 'X'])
                .ok_or_else(|| format!("bad action {arg:?}: expected resize:WxH"))?;
            let n = |v: &str| v.parse::<u16>().map_err(|_| format!("bad action {arg:?}: expected resize:WxH"));
            let (w, h) = (n(w)?, n(h)?);
            if w < 20 || h < 8 {
                return Err(format!("bad action {arg:?}: at least 20x8"));
            }
            Action::Resize(w, h)
        }
        "wait" => Action::Wait(need("text")?.to_string()),
        "wait-gone" => Action::WaitGone(need("text")?.to_string()),
        _ => {
            return Err(format!(
                "unknown action {verb:?} in {arg:?} (key, type, click, rclick, drag, scroll-up, scroll-down, resize, wait, wait-gone)"
            ))
        }
    })
}

/// Parse a script: one action per line; blank lines and lines starting with `#` are skipped.
/// Errors name the line.
pub fn parse_script(text: &str) -> Result<Vec<Action>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let l = line.trim_start();
        if l.trim().is_empty() || l.starts_with('#') {
            continue;
        }
        out.push(
            parse_action(l.trim_end_matches(['\r', '\n']))
                .map_err(|e| format!("line {}: {e}", i + 1))?,
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_with_modifiers_and_names() {
        assert_eq!(
            parse_key("C-b"),
            Ok((KeyCode::Char('b'), KeyModifiers::CONTROL))
        );
        assert_eq!(parse_key("q"), Ok((KeyCode::Char('q'), KeyModifiers::NONE)));
        assert_eq!(
            parse_key("G"),
            Ok((KeyCode::Char('G'), KeyModifiers::SHIFT))
        );
        assert_eq!(parse_key("-"), Ok((KeyCode::Char('-'), KeyModifiers::NONE)));
        assert_eq!(
            parse_key("C--"),
            Ok((KeyCode::Char('-'), KeyModifiers::CONTROL))
        );
        assert_eq!(
            parse_key("S-Tab"),
            Ok((KeyCode::BackTab, KeyModifiers::SHIFT))
        );
        assert_eq!(
            parse_key("C-M-Enter"),
            Ok((KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::ALT))
        );
        assert_eq!(
            parse_key("D-Enter"),
            Ok((KeyCode::Enter, KeyModifiers::SUPER))
        );
        assert_eq!(
            parse_key("PgDn"),
            Ok((KeyCode::PageDown, KeyModifiers::NONE))
        );
        assert_eq!(parse_key("F5"), Ok((KeyCode::F(5), KeyModifiers::NONE)));
        assert!(parse_key("F13").is_err());
        assert!(parse_key("Bogus").is_err());
    }

    #[test]
    fn actions_and_targets() {
        assert_eq!(
            parse_action("key:C-b c"),
            Ok(Action::Keys(vec![
                (KeyCode::Char('b'), KeyModifiers::CONTROL),
                (KeyCode::Char('c'), KeyModifiers::NONE)
            ]))
        );
        assert_eq!(parse_action("type:a: b"), Ok(Action::Type("a: b".into())));
        assert_eq!(
            parse_action("click:3,4"),
            Ok(Action::Click(Target::At(3, 4)))
        );
        assert_eq!(
            parse_action("rclick:@New Task"),
            Ok(Action::RightClick(Target::Text("New Task".into())))
        );
        assert_eq!(
            parse_action("drag:@t3 · shell->40,30"),
            Ok(Action::Drag(
                Target::Text("t3 · shell".into()),
                Target::At(40, 30)
            ))
        );
        assert_eq!(
            parse_action("scroll-up:10,20"),
            Ok(Action::Scroll {
                up: true,
                at: Target::At(10, 20)
            })
        );
        assert_eq!(parse_action("resize:100x30"), Ok(Action::Resize(100, 30)));
        assert_eq!(
            parse_action("wait:Spawn: x"),
            Ok(Action::Wait("Spawn: x".into()))
        );
        assert_eq!(
            parse_action("wait-gone:Busy"),
            Ok(Action::WaitGone("Busy".into()))
        );
        for bad in [
            "key",
            "click:3",
            "click:@",
            "drag:1,2",
            "resize:10x2",
            "nap:5",
            "wait:",
        ] {
            assert!(parse_action(bad).is_err(), "{bad} should be rejected");
        }
        assert!(!Action::Wait("x".into()).is_input() && !Action::Resize(80, 24).is_input());
        assert!(Action::Type("x".into()).is_input());
    }

    #[test]
    fn script_skips_comments_and_names_the_bad_line() {
        let a = parse_script("# open the shortcuts\n\nkey:?\n  wait:Shortcuts\n").unwrap();
        assert_eq!(a.len(), 2);
        let e = parse_script("key:?\nfrobnicate:1\n").unwrap_err();
        assert!(e.starts_with("line 2:"), "{e}");
    }
}
