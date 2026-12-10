//! Coloured human output, through `anstream`: colour only when the stream
//! is a terminal (or `--color always`, `CLICOLOR_FORCE`), never with
//! `NO_COLOR` or `--color never`. Without colour the escape codes are
//! stripped, so the text is the same as without styling. MR references and
//! workspace names are links with colour on both stdout and stderr
//! ([`crate::mr_ref`], [`crate::workspace_link`]).

use std::{cell::RefCell, fmt::Display, io::Write};

use anstream::ColorChoice;
use anstyle::{AnsiColor, Style};

/// The global `--color`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ColorWhen {
    /// On a terminal, unless NO_COLOR is set (CLICOLOR_FORCE forces it).
    Auto,
    Always,
    Never,
}

/// Sets the colour choice for every stream of the process, and whether MR
/// references and workspace names are links: with colour on stdout and
/// stderr both, so that a message prints its plain URL wherever one of them
/// has no colour.
pub fn init(when: ColorWhen) {
    match when {
        ColorWhen::Auto => ColorChoice::Auto,
        ColorWhen::Always => ColorChoice::Always,
        ColorWhen::Never => ColorChoice::Never,
    }
    .write_global();
    crate::mr_ref::set_links(stdout_colored() && stderr_colored());
}

/// Whether stdout gets colour, as the choice and the stream decide.
pub fn stdout_colored() -> bool {
    anstream::AutoStream::choice(&std::io::stdout()) != ColorChoice::Never
}

/// Whether stderr gets colour, as the choice and the stream decide.
pub fn stderr_colored() -> bool {
    anstream::AutoStream::choice(&std::io::stderr()) != ColorChoice::Never
}

/// The `swl <cmd>:` prefix of a message.
pub const PREFIX: Style = Style::new().bold();
pub const BOLD: Style = Style::new().bold();
/// Detail lines and tree glyphs.
pub const DIM: Style = Style::new().dimmed();
/// What is not known.
pub const BAD: Style = AnsiColor::Red.on_default();
pub const GOOD: Style = AnsiColor::Green.on_default();
pub const WARN: Style = AnsiColor::Yellow.on_default();
pub const ERROR: Style = AnsiColor::Red.on_default().bold();
/// What waits for the owner: the one thing they have to do.
pub const OWNER: Style = AnsiColor::Magenta.on_default().bold();
/// What waits for nobody: CI, a mirror.
pub const NOBODY: Style = AnsiColor::Cyan.on_default();

/// The style of a message's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Good,
    Warn,
    Error,
    Owner,
    Nobody,
}

impl Tone {
    pub fn style(self) -> Style {
        match self {
            Tone::Plain => Style::new(),
            Tone::Good => GOOD,
            Tone::Warn => WARN,
            Tone::Error => ERROR,
            Tone::Owner => OWNER,
            Tone::Nobody => NOBODY,
        }
    }
}

/// `text` in `style`; the codes are stripped where there is no colour.
pub fn paint(style: Style, text: impl Display) -> String {
    let text = text.to_string();
    if style == Style::new() || text.is_empty() {
        return text;
    }
    format!("{}{text}{}", style.render(), style.render_reset())
}

/// `text` as an OSC 8 hyperlink to `uri`, underlined so that it looks like
/// one. Underline on and off (SGR 4/24), not a full reset, so that the style
/// of the message around the link stays.
pub fn hyperlink(uri: &str, text: &str) -> String {
    format!("\x1b]8;;{uri}\x1b\\\x1b[4m{text}\x1b[24m\x1b]8;;\x1b\\")
}

/// The width of `s` in a column: its visible characters, without escape
/// codes (colours, links).
pub fn width(s: &str) -> usize {
    anstream::adapter::strip_str(s)
        .map(|p| p.chars().count())
        .sum()
}

/// The spaces that pad a cell `used` wide to `w`.
pub fn pad(w: usize, used: usize) -> String {
    " ".repeat(w.saturating_sub(used))
}

/// `<prefix>: <msg>`, the message in `tone`.
pub fn line(prefix: &str, tone: Tone, msg: impl Display) -> String {
    format!("{}: {}", paint(PREFIX, prefix), paint(tone.style(), msg))
}

/// `<prefix>: <msg>` on stdout ([`out`]), the message in `tone`.
pub fn say(prefix: &str, tone: Tone, msg: impl Display) {
    out(line(prefix, tone, msg));
}

thread_local! {
    /// The lines [`tell`] keeps on this thread, inside [`captured`].
    static CAPTURED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    /// The lines [`out`] keeps on this thread, inside [`captured_stdout`].
    static CAPTURED_STDOUT: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// A line of progress on stdout, or kept by the innermost
/// [`captured_stdout`]: the lines of the multi-step commands
/// ([`crate::report::Report`]) and of the steps they share (`start`, `env`),
/// which `swl land --follow` shows in its own display.
pub fn out(line: impl Display) {
    let line = line.to_string();
    let line = CAPTURED_STDOUT.with(|c| match c.borrow_mut().as_mut() {
        Some(lines) => {
            lines.push(line);
            None
        }
        None => Some(line),
    });
    if let Some(line) = line {
        let _ = writeln!(anstream::stdout(), "{line}");
    }
}

/// `f`'s answer and the lines it writes with [`out`] on this thread, kept
/// rather than written.
pub fn captured_stdout<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    let outer = CAPTURED_STDOUT.with(|c| c.borrow_mut().replace(Vec::new()));
    let answer = f();
    let lines = CAPTURED_STDOUT.with(|c| std::mem::replace(&mut *c.borrow_mut(), outer));
    (answer, lines.unwrap_or_default())
}

/// `<prefix>: <msg>` on stderr, the message in `tone`; kept instead inside
/// [`captured`].
pub fn tell(prefix: &str, tone: Tone, msg: impl Display) {
    emit(line(prefix, tone, msg));
}

/// `<prefix>: <msg>` on stderr at once, also inside [`captured`]: for a
/// warning about the whole run, told by whichever thread meets it first,
/// which so comes before the lines that the threads' captures [`replay`]
/// once they are done.
pub fn tell_at_once(prefix: &str, tone: Tone, msg: impl Display) {
    let _ = writeln!(anstream::stderr(), "{}", line(prefix, tone, msg));
}

/// A line on stderr, or kept by the innermost [`captured`].
fn emit(text: String) {
    let text = CAPTURED.with(|c| match c.borrow_mut().as_mut() {
        Some(lines) => {
            lines.push(text);
            None
        }
        None => Some(text),
    });
    if let Some(text) = text {
        let _ = writeln!(anstream::stderr(), "{text}");
    }
}

/// `f`'s answer and the lines it [`tell`]s on this thread, kept rather than
/// written, for [`replay`] in an order of the caller's: work done on
/// several threads tells in the order it would one after another.
pub fn captured<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    let outer = CAPTURED.with(|c| c.borrow_mut().replace(Vec::new()));
    let answer = f();
    let lines = CAPTURED.with(|c| std::mem::replace(&mut *c.borrow_mut(), outer));
    (answer, lines.unwrap_or_default())
}

/// Writes the lines of [`captured`] on stderr (or keeps them in an
/// enclosing capture).
pub fn replay(lines: Vec<String>) {
    lines.into_iter().for_each(emit);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn painted_text_strips_to_the_plain_text() {
        let text = line("swl land", Tone::Owner, "waits for the owner: merge x#1");
        assert_ne!(text, "swl land: waits for the owner: merge x#1");
        let mut plain = anstream::StripStream::new(Vec::new());
        write!(plain, "{text}").unwrap();
        assert_eq!(
            String::from_utf8(plain.into_inner()).unwrap(),
            "swl land: waits for the owner: merge x#1"
        );
        assert_eq!(paint(Style::new(), "x"), "x");
        assert_eq!(paint(PREFIX, ""), "");
    }

    #[test]
    fn stdout_lines_are_kept_inside_a_capture() {
        let ((), lines) = captured_stdout(|| {
            out("one");
            let ((), inner) = captured_stdout(|| out("two"));
            assert_eq!(inner, ["two"]);
            say("swl", Tone::Plain, "three");
        });
        let plain: Vec<String> = lines
            .iter()
            .map(|l| anstream::adapter::strip_str(l).to_string())
            .collect();
        assert_eq!(plain, ["one", "swl: three"]);
    }

    #[test]
    fn told_lines_are_kept_inside_a_capture_in_their_order() {
        let ((), outer) = captured(|| {
            tell("swl", Tone::Warn, "one");
            let ((), inner) = captured(|| tell("swl", Tone::Warn, "two"));
            assert_eq!(inner.len(), 1);
            tell("swl", Tone::Warn, "three");
            replay(inner);
        });
        let plain: Vec<String> = outer
            .iter()
            .map(|l| anstream::adapter::strip_str(l).to_string())
            .collect();
        assert_eq!(plain, ["swl: one", "swl: three", "swl: two"]);
    }
}
