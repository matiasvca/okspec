//! Colored Unicode block banner for the `okspec` CLI (`ADR-001`: lives strictly in `src/cli/`).
//!
//! Palette:
//! - `"ok"`   : lilac-to-violet gradient (`#C084FC -> #8B5CF6`) with deep violet 3D shadows (`#6D28D9`).
//! - `"spec"` : glacial-white gradient (`#F8FAFC -> #CBD5E1`) with slate 3D shadows (`#475569`).
//!
//! Respects `NO_COLOR`, `TERM=dumb`, and TTY detection (`IsTerminal`), so piped outputs
//! remain plain text and `okspec mcp` / `--json` commands are never touched.

use std::env;
use std::fmt::Write as _;
use std::io::{self, IsTerminal};

const BANNER_LINES: [&str; 6] = [
    " ██████╗ ██╗  ██╗███████╗██████╗ ███████╗ ██████╗",
    "██╔═══██╗██║ ██╔╝██╔════╝██╔══██╗██╔════╝██╔════╝",
    "██║   ██║█████╔╝ ███████╗██████╔╝█████╗  ██║     ",
    "██║   ██║██╔═██╗ ╚════██║██╔═══╝ ██╔══╝  ██║     ",
    "╚██████╔╝██║  ██╗███████║██║     ███████╗╚██████╗",
    " ╚═════╝ ╚═╝  ╚═╝╚══════╝╚═╝     ╚══════╝ ╚═════╝",
];

/// Column index where `"ok"` ends (columns `0..17`) and `"spec"` begins (columns `17..49`).
const OK_END_COL: usize = 17;
const TOTAL_COLS: usize = 49;

const OK_START: (u8, u8, u8) = (192, 132, 252); // #C084FC
const OK_END: (u8, u8, u8) = (139, 92, 246); // #8B5CF6
const OK_SHADOW: (u8, u8, u8) = (109, 40, 217); // #6D28D9

const SPEC_START: (u8, u8, u8) = (248, 250, 252); // #F8FAFC
const SPEC_END: (u8, u8, u8) = (203, 213, 225); // #CBD5E1
const SPEC_SHADOW: (u8, u8, u8) = (71, 85, 105); // #475569

const MUTED: (u8, u8, u8) = (100, 116, 139); // #64748B
const SUBTITLE_TEXT: (u8, u8, u8) = (203, 213, 225); // #CBD5E1
const ACCENT: (u8, u8, u8) = (192, 132, 252); // #C084FC

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";

fn is_shadow(ch: char) -> bool {
    matches!(ch, '╔' | '╗' | '╚' | '╝' | '═' | '║')
}

fn lerp_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let r = (f32::from(a.0) + (f32::from(b.0) - f32::from(a.0)) * t).round() as u8;
    let g = (f32::from(a.1) + (f32::from(b.1) - f32::from(a.1)) * t).round() as u8;
    let bl = (f32::from(a.2) + (f32::from(b.2) - f32::from(a.2)) * t).round() as u8;
    (r, g, bl)
}

fn char_color(col: usize, ch: char) -> (u8, u8, u8) {
    if col < OK_END_COL {
        if is_shadow(ch) {
            OK_SHADOW
        } else {
            let t = col as f32 / (OK_END_COL - 1) as f32;
            lerp_rgb(OK_START, OK_END, t)
        }
    } else if is_shadow(ch) {
        SPEC_SHADOW
    } else {
        let span = (TOTAL_COLS - OK_END_COL - 1) as f32;
        let t = (col - OK_END_COL) as f32 / span;
        lerp_rgb(SPEC_START, SPEC_END, t)
    }
}

fn fg(rgb: (u8, u8, u8)) -> String {
    format!("\x1b[38;2;{};{};{}m", rgb.0, rgb.1, rgb.2)
}

/// Determines whether stdout should emit ANSI 24-bit color sequences.
pub fn stdout_supports_color() -> bool {
    if env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    if env::var("CLICOLOR_FORCE").is_ok_and(|v| v != "0" && !v.is_empty()) {
        return true;
    }
    if env::var("TERM").is_ok_and(|v| v.eq_ignore_ascii_case("dumb")) {
        return false;
    }
    io::stdout().is_terminal()
}

/// Renders the `okspec` Unicode block logo + subtitle line.
pub fn render_banner(use_color: bool) -> String {
    let mut out = String::with_capacity(2048);

    for line in BANNER_LINES {
        if !use_color {
            out.push_str(line);
            out.push('\n');
            continue;
        }

        let mut last_rgb: Option<(u8, u8, u8)> = None;
        for (col, ch) in line.chars().enumerate() {
            if ch == ' ' {
                out.push(' ');
                continue;
            }
            let rgb = char_color(col, ch);
            if last_rgb != Some(rgb) {
                let _ = write!(out, "\x1b[38;2;{};{};{}m", rgb.0, rgb.1, rgb.2);
                last_rgb = Some(rgb);
            }
            out.push(ch);
        }
        if last_rgb.is_some() {
            out.push_str(RESET);
        }
        out.push('\n');
    }

    let version = env!("CARGO_PKG_VERSION");
    if use_color {
        let _ = writeln!(
            out,
            " {BOLD}{}v{version}{RESET} {}·{RESET} {}Local-First Agentic SDD Workbench{RESET}",
            fg(ACCENT),
            fg(MUTED),
            fg(SUBTITLE_TEXT),
        );
    } else {
        let _ = writeln!(out, " v{version} · Local-First Agentic SDD Workbench");
    }

    out
}

/// Renders the full welcome screen shown when running `okspec` with no subcommand.
pub fn render_welcome(use_color: bool) -> String {
    let mut out = String::with_capacity(3072);
    out.push('\n');
    out.push_str(&render_banner(use_color));
    out.push('\n');

    let commands = [
        ("init", "Initialize docs/sdd/, .okspec/state.db, and lock.json"),
        ("next", "Generate or refine the next SDD phase with auto-repair"),
        ("review", "Inspect artifact status and run the deterministic Spec Linter"),
        ("edit", "Open the current artifact in $EDITOR and re-lint on exit"),
        ("ok", "Approve and seal the gate with SHA-256 (optional KB promotion)"),
        ("status", "Show gate states, SHA-256 hashes, and MCP task progress"),
        ("trace", "Print the INT -> REQ -> ADR -> TASK traceability tree"),
        ("export", "Generate AGENTS.md, CLAUDE.md, and task prompt-pack"),
        ("ui", "Launch the 100% offline local web viewer on 127.0.0.1"),
        ("metrics", "Show Local vs. BYOK telemetry and estimated savings"),
        ("model", "Interactively select the default LLM provider and model"),
        ("config", "View or edit global settings (~/.okspec/config.toml)"),
        ("mcp", "Start the embedded JSON-RPC 2.0 MCP server over stdio"),
    ];

    if use_color {
        let _ = writeln!(
            out,
            " {BOLD}{}Core commands:{RESET}",
            fg(SPEC_START)
        );
        for (name, desc) in commands {
            let _ = writeln!(
                out,
                "   {}{name:<10}{RESET} {}{desc}{RESET}",
                fg(ACCENT),
                fg(SUBTITLE_TEXT)
            );
        }
        let _ = writeln!(
            out,
            "\n {}Run{} {}okspec --help{} {}to see all options and flags.{RESET}",
            fg(MUTED),
            RESET,
            fg(SPEC_START),
            RESET,
            fg(MUTED),
        );
    } else {
        out.push_str(" Core commands:\n");
        for (name, desc) in commands {
            let _ = writeln!(out, "   {name:<10} {desc}");
        }
        out.push_str("\n Run `okspec --help` to see all options and flags.\n");
    }

    out
}

/// Prints the welcome banner + quick command overview to `stdout`.
pub fn print_welcome() {
    print!("{}", render_welcome(stdout_supports_color()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_lines_have_expected_char_width() {
        for line in BANNER_LINES {
            assert_eq!(line.chars().count(), TOTAL_COLS);
        }
    }

    #[test]
    fn plain_banner_contains_no_ansi_escapes() {
        let plain = render_welcome(false);
        assert!(plain.contains("██████╗"));
        assert!(plain.contains("Local-First Agentic SDD Workbench"));
        assert!(!plain.contains("\x1b["));
    }

    #[test]
    fn colored_banner_uses_ok_purple_and_spec_glacial_palette() {
        let colored = render_banner(true);
        // "ok" starts near #C084FC and uses #6D28D9 for 3D shadows
        assert!(colored.contains("\x1b[38;2;109;40;217m"));
        // "spec" starts at #F8FAFC and uses #475569 for 3D shadows
        assert!(colored.contains("\x1b[38;2;248;250;252m"));
        assert!(colored.contains("\x1b[38;2;71;85;105m"));
        assert!(colored.contains(RESET));
    }
}
