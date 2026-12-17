//! Which graphics protocol the outer terminal speaks, and how that was found.
//!
//! One query goes to the terminal when the TUI starts (outside any synchronized update): the
//! kitty graphics query, `XTVERSION` (`CSI > q`, answered `DCS > | <name> <version> ST`), DA1
//! (`CSI c`, sixel), the cell size in pixels (`CSI 16 t`) and a device status report
//! (`CSI 5 n`) that every terminal answers last, so the reader knows when to stop. The replies
//! are read within [`QUERY_TIMEOUT`] (restarted by each reply chunk, as `ratatui-image` does).
//!
//! The protocol is then chosen by [`decide`], in this order:
//! 1. `AGSTEW_IMAGE_PROTOCOL`;
//! 2. the environment `ratatui-image` trusts: inside tmux the outer terminal's variables
//!    (`KITTY_WINDOW_ID` → kitty, `ITERM_SESSION_ID` / `WEZTERM_EXECUTABLE` → iTerm2), else
//!    `TERM_PROGRAM` naming a terminal that speaks iTerm2 (WezTerm, iTerm.app, …) or
//!    `LC_TERMINAL=iTerm2`;
//! 3. the terminal's own name from `XTVERSION`, when it names one of those iTerm2 terminals.
//!    This works where the environment does not reach, e.g. over SSH (which does not forward
//!    `TERM_PROGRAM`). It matters for WezTerm: it answers the kitty graphics query, but does
//!    not implement kitty's Unicode placeholders, which `ratatui-image` draws kitty images
//!    with, so kitty pictures show up there as a grid of replacement boxes;
//! 4. a kitty graphics reply → kitty (kitty, ghostty, …);
//! 5. sixel in the DA1 reply → sixel;
//! 6. unicode half blocks.

use ratatui_image::picker::{
    cap_parser::{Parser, Response},
    ProtocolType,
};
use std::io::{Read, Write};
use std::time::Duration;

/// How long to wait for the terminal (each reply chunk restarts it), as in `ratatui-image`.
pub const QUERY_TIMEOUT: Duration = Duration::from_millis(2000);

/// Terminals that speak the iTerm2 inline image protocol, by the first word of their
/// `XTVERSION` name (lower case). The same terminals `ratatui-image` picks iTerm2 for when
/// `TERM_PROGRAM` names them (VS Code answers as `xterm.js`,
/// which is left to its replies).
const ITERM2_TERMINALS: [&str; 8] = [
    "wezterm",
    "iterm2",
    "mintty",
    "tabby",
    "hyper",
    "rio",
    "bobcat",
    "warpterminal",
];

/// What the terminal answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Replies {
    /// `ESC _ G i=31;OK ESC \`
    pub kitty: bool,
    /// `4` in the DA1 reply.
    pub sixel: bool,
    /// Cell size in pixels from `CSI 6 ; h ; w t`.
    pub cell: Option<(u16, u16)>,
    /// The name in the `XTVERSION` reply, e.g. `WezTerm 20240203-110809-5046fc22`.
    pub xtversion: Option<String>,
    /// The device status report (the last reply) arrived.
    pub complete: bool,
}

/// The query, wrapped for tmux passthrough when `is_tmux`.
pub fn query_sequence(is_tmux: bool) -> String {
    let (start, esc, end) = Parser::escape_tmux(is_tmux);
    format!("{start}{esc}_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA{esc}\\{esc}[>q{esc}[c{esc}[16t{esc}[5n{end}")
}

/// Parse the terminal's replies (as much as arrived; [`Replies::complete`] says whether the
/// last one did).
pub fn parse_replies(bytes: &[u8]) -> Replies {
    let mut r = Replies {
        xtversion: parse_xtversion(bytes),
        ..Replies::default()
    };
    let mut parser = Parser::new();
    for &b in bytes {
        for resp in parser.push(char::from(b)) {
            match resp {
                Response::Kitty => r.kitty = true,
                Response::Sixel => r.sixel = true,
                Response::CellSize(Some(px)) => r.cell = Some(px),
                Response::Status => r.complete = true,
                _ => {}
            }
        }
        if r.complete {
            break;
        }
    }
    r
}

/// The name in an `XTVERSION` reply (`ESC P > | <name> ESC \`, or ended by BEL).
pub fn parse_xtversion(bytes: &[u8]) -> Option<String> {
    const START: &[u8] = b"\x1bP>|";
    let at = bytes.windows(START.len()).position(|w| w == START)? + START.len();
    let rest = &bytes[at..];
    let end = rest.iter().position(|&b| b == 0x1b || b == 0x07)?;
    let name: String = String::from_utf8_lossy(&rest[..end])
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Whether an `XTVERSION` name is a terminal known to speak the iTerm2 image protocol.
pub fn is_iterm2_terminal(name: &str) -> bool {
    let first = name.split([' ', '(']).next().unwrap_or("").to_ascii_lowercase();
    ITERM2_TERMINALS.contains(&first.as_str())
}

/// Whether the TUI runs inside tmux.
pub fn is_tmux(env: &dyn Fn(&str) -> Option<String>) -> bool {
    env("TERM").is_some_and(|t| t.starts_with("tmux")) || env("TERM_PROGRAM").is_some_and(|t| t == "tmux")
}

/// The protocol the environment names (the rules of `ratatui-image`), and which variable did.
pub fn env_protocol(env: &dyn Fn(&str) -> Option<String>) -> Option<(ProtocolType, String)> {
    if is_tmux(env) {
        for (var, proto) in [
            ("KITTY_WINDOW_ID", ProtocolType::Kitty),
            ("ITERM_SESSION_ID", ProtocolType::Iterm2),
            ("WEZTERM_EXECUTABLE", ProtocolType::Iterm2),
        ] {
            if env(var).is_some_and(|v| !v.is_empty()) {
                return Some((proto, format!("tmux, {var} set")));
            }
        }
        return None;
    }
    if let Some(tp) = env("TERM_PROGRAM") {
        let names = [
            "iTerm",
            "WezTerm",
            "mintty",
            "vscode",
            "Tabby",
            "Hyper",
            "rio",
            "Bobcat",
            "WarpTerminal",
        ];
        if names.iter().any(|n| tp.contains(n)) {
            return Some((ProtocolType::Iterm2, format!("TERM_PROGRAM={tp}")));
        }
    }
    match env("LC_TERMINAL") {
        Some(lc) if lc.contains("iTerm") => Some((ProtocolType::Iterm2, format!("LC_TERMINAL={lc}"))),
        _ => None,
    }
}

/// Choose the protocol (see the module docs for the order) and say how it was chosen.
/// `replies` is `None` when the terminal did not answer (or was not asked).
pub fn decide(
    forced: Option<ProtocolType>,
    env: Option<(ProtocolType, String)>,
    replies: Option<&Replies>,
) -> (ProtocolType, String) {
    if let Some(p) = forced {
        return (p, "AGSTEW_IMAGE_PROTOCOL".into());
    }
    if let Some((p, why)) = env {
        return (p, why);
    }
    let Some(r) = replies else {
        return (ProtocolType::Halfblocks, "no answer from the terminal".into());
    };
    let named = r.xtversion.as_deref();
    if let Some(name) = named.filter(|n| is_iterm2_terminal(n)) {
        return (ProtocolType::Iterm2, format!("XTVERSION {name}"));
    }
    let also = named.map(|n| format!(", XTVERSION {n}")).unwrap_or_default();
    if r.kitty {
        return (ProtocolType::Kitty, format!("kitty graphics reply{also}"));
    }
    if r.sixel {
        return (ProtocolType::Sixel, format!("sixel in DA1{also}"));
    }
    (ProtocolType::Halfblocks, format!("no graphics reply{also}"))
}

/// Ask the terminal on stdin/stdout (raw mode is turned on for the query when it is off).
/// `None` when nothing complete came back within [`QUERY_TIMEOUT`].
pub fn query_terminal(is_tmux: bool) -> Option<Replies> {
    use std::sync::mpsc;
    let was_raw = crossterm::terminal::is_raw_mode_enabled().unwrap_or(false);
    if !was_raw && crossterm::terminal::enable_raw_mode().is_err() {
        return None;
    }
    if is_tmux {
        // Let the queries (and later the pictures) through to the outer terminal.
        let _ = std::process::Command::new("tmux")
            .args(["set", "-p", "allow-passthrough", "on"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let sent = {
        let mut out = std::io::stdout();
        out.write_all(query_sequence(is_tmux).as_bytes())
            .and_then(|_| out.flush())
    };
    let result = sent.ok().and_then(|_| {
        let (tx, rx) = mpsc::channel::<Option<Vec<u8>>>();
        // The reader stops after the last reply; on a timeout it is left blocked in `read`,
        // as `ratatui-image`'s is.
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 256];
            loop {
                match std::io::stdin().read(&mut chunk) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(None);
                        return;
                    }
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
                let done = parse_replies(&buf).complete;
                if tx.send(Some(buf.clone())).is_err() || done {
                    return;
                }
            }
        });
        loop {
            let bytes = rx.recv_timeout(QUERY_TIMEOUT).ok()??;
            let r = parse_replies(&bytes);
            if r.complete {
                return Some(r);
            }
        }
    });
    if !was_raw {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEZTERM: &[u8] =
        b"\x1b_Gi=31;OK\x1b\\\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\\x1b[?65;4;6;18;22c\x1b[6;33;17t\x1b[0n";
    const KITTY: &[u8] = b"\x1b_Gi=31;OK\x1b\\\x1b[?62;c\x1b[6;34;17t\x1b[0n";

    fn env_of(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn query_asks_xtversion_before_the_final_status_report() {
        let q = query_sequence(false);
        assert!(q.starts_with("\x1b_Gi=31,"), "{q:?}");
        assert!(q.contains("\x1b[>q") && q.contains("\x1b[16t"), "{q:?}");
        assert!(q.ends_with("\x1b[5n"), "{q:?}");
        let t = query_sequence(true);
        assert!(
            t.starts_with("\x1bPtmux;") && t.contains("\x1b\x1b[>q") && t.ends_with("\x1b\\"),
            "{t:?}"
        );
    }

    #[test]
    fn parses_wezterm_replies_including_xtversion() {
        let r = parse_replies(WEZTERM);
        assert_eq!(
            r,
            Replies {
                kitty: true,
                sixel: true,
                cell: Some((17, 33)),
                xtversion: Some("WezTerm 20240203-110809-5046fc22".into()),
                complete: true,
            }
        );
        let k = parse_replies(KITTY);
        assert!(k.kitty && !k.sixel && k.xtversion.is_none() && k.complete);
        assert_eq!(k.cell, Some((17, 34)));
        // Not complete before the status report.
        assert!(!parse_replies(&WEZTERM[..WEZTERM.len() - 4]).complete);
        assert_eq!(
            parse_xtversion(b"\x1bP>|kitty(0.35.2)\x07"),
            Some("kitty(0.35.2)".into())
        );
        assert_eq!(parse_xtversion(b"\x1bP>|\x1b\\"), None);
        assert_eq!(parse_xtversion(b"\x1bP>|WezTerm"), None, "unterminated");
    }

    #[test]
    fn iterm2_terminals_by_xtversion_name() {
        for n in [
            "WezTerm 20240203-110809-5046fc22",
            "iTerm2 3.5.4",
            "mintty 3.7.1",
            "rio 0.2.1",
        ] {
            assert!(is_iterm2_terminal(n), "{n}");
        }
        for n in [
            "kitty(0.35.2)",
            "ghostty 1.1.3",
            "tmux 3.4",
            "foot(1.18.0)",
            "XTerm(390)",
            "riot 1",
        ] {
            assert!(!is_iterm2_terminal(n), "{n}");
        }
    }

    #[test]
    fn wezterm_by_xtversion_gets_iterm2_even_though_it_answers_kitty() {
        let r = parse_replies(WEZTERM);
        assert_eq!(
            decide(None, None, Some(&r)),
            (
                ProtocolType::Iterm2,
                "XTVERSION WezTerm 20240203-110809-5046fc22".into()
            )
        );
    }

    #[test]
    fn kitty_reply_without_xtversion_stays_kitty() {
        let r = parse_replies(KITTY);
        assert_eq!(
            decide(None, None, Some(&r)),
            (ProtocolType::Kitty, "kitty graphics reply".into())
        );
        let mut g = r.clone();
        g.xtversion = Some("ghostty 1.1.3".into());
        assert_eq!(
            decide(None, None, Some(&g)),
            (
                ProtocolType::Kitty,
                "kitty graphics reply, XTVERSION ghostty 1.1.3".into()
            )
        );
    }

    #[test]
    fn env_override_wins_then_environment_then_replies() {
        let r = parse_replies(WEZTERM);
        assert_eq!(
            decide(Some(ProtocolType::Kitty), None, Some(&r)),
            (ProtocolType::Kitty, "AGSTEW_IMAGE_PROTOCOL".into())
        );
        let env = env_protocol(&env_of(&[("TERM_PROGRAM", "WezTerm")]));
        assert_eq!(env, Some((ProtocolType::Iterm2, "TERM_PROGRAM=WezTerm".into())));
        assert_eq!(
            decide(Some(ProtocolType::Halfblocks), env.clone(), Some(&r)).0,
            ProtocolType::Halfblocks
        );
        let k = parse_replies(KITTY);
        assert_eq!(
            decide(None, env, Some(&k)),
            (ProtocolType::Iterm2, "TERM_PROGRAM=WezTerm".into())
        );
        let tmux = env_of(&[
            ("TERM", "tmux-256color"),
            ("TERM_PROGRAM", "tmux"),
            ("KITTY_WINDOW_ID", "3"),
        ]);
        assert!(is_tmux(&tmux));
        assert_eq!(
            env_protocol(&tmux),
            Some((ProtocolType::Kitty, "tmux, KITTY_WINDOW_ID set".into()))
        );
        // Outside tmux KITTY_WINDOW_ID is not trusted; LC_TERMINAL (forwarded by iTerm2's ssh) is.
        assert_eq!(env_protocol(&env_of(&[("KITTY_WINDOW_ID", "3")])), None);
        assert_eq!(
            env_protocol(&env_of(&[("LC_TERMINAL", "iTerm2")])),
            Some((ProtocolType::Iterm2, "LC_TERMINAL=iTerm2".into()))
        );
    }

    #[test]
    fn no_answer_or_no_graphics_falls_back_to_halfblocks_or_sixel() {
        assert_eq!(
            decide(None, None, None),
            (ProtocolType::Halfblocks, "no answer from the terminal".into())
        );
        let plain = parse_replies(b"\x1b[?1;2c\x1b[0n");
        assert_eq!(
            decide(None, None, Some(&plain)),
            (ProtocolType::Halfblocks, "no graphics reply".into())
        );
        let sixel = parse_replies(b"\x1bP>|foot(1.18.0)\x1b\\\x1b[?62;4c\x1b[0n");
        assert_eq!(
            decide(None, None, Some(&sixel)),
            (ProtocolType::Sixel, "sixel in DA1, XTVERSION foot(1.18.0)".into())
        );
    }
}
