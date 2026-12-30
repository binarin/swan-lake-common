//! What a follow run shows. On a terminal (stdout one, `TERM` not `dumb`):
//! the picture followed, under a line with a spinner and what the run does
//! now (`reading: git fetch`, `next look in 7s`), with the last lines of its
//! log under it, in the terminal's alternate screen, redrawn from its top
//! each time, so that the picture stays where it is, and what the terminal
//! showed before is still there after it; plain ANSI cursor moves (no
//! terminal library). Elsewhere: the lines of the log as they come. At the
//! end, both: every line, then the last picture, which stays (live: back on
//! the normal screen).

use std::{
    io::Write,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use crate::style::{self, DIM, Tone, paint, width};

/// How often the live display is redrawn while the run is busy or waits,
/// turning its spinner.
pub(crate) const TICK: Duration = Duration::from_millis(125);

/// The spinner's frames, one per [`TICK`].
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

#[derive(Debug)]
enum Out {
    Stdout,
    /// Shared, so that a test can read the frames while another thread
    /// draws them.
    #[cfg(test)]
    Captured(Captured),
    /// The bytes written, as a terminal gets them; shared, so that a test
    /// sees also what a display writes as it is dropped.
    #[cfg(test)]
    Terminal(std::sync::Arc<std::sync::Mutex<String>>),
}

/// The lines a captured display keeps.
#[cfg(test)]
pub(crate) type Captured = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// The display of one follow run of `cmd`.
#[derive(Debug)]
pub(crate) struct Display {
    cmd: &'static str,
    /// The picture redrawn in place.
    live: bool,
    out: Out,
    /// Every line of the log so far.
    log: Vec<String>,
    /// Whether the frames are drawn in the alternate screen, entered at the
    /// first one.
    alternate: bool,
    /// Asks the terminal's rows and columns; each frame does, so that a
    /// frame after a resize fits the terminal as it is now.
    measure: fn() -> Option<(usize, usize)>,
    /// Whether the plain display said what it follows.
    begun: bool,
    /// When it was made: the spinner turns from then.
    made: Instant,
}

impl Display {
    /// On stdout: live on a terminal.
    pub(crate) fn stdout(cmd: &'static str) -> Self {
        use std::io::IsTerminal;
        let live =
            std::io::stdout().is_terminal() && std::env::var("TERM").map_or(true, |t| t != "dumb");
        Self {
            cmd,
            live,
            out: Out::Stdout,
            log: Vec::new(),
            alternate: false,
            measure: terminal_size,
            begun: false,
            made: Instant::now(),
        }
    }

    /// A plain display of `cmd` that keeps its lines, without styles, for
    /// tests.
    #[cfg(test)]
    pub(crate) fn captured_for(cmd: &'static str) -> Self {
        Self {
            cmd,
            live: false,
            out: Out::Captured(Captured::default()),
            log: Vec::new(),
            alternate: false,
            measure: terminal_size,
            begun: false,
            made: Instant::now(),
        }
    }

    /// [`Display::captured_for`], live: it keeps the lines of its frames.
    #[cfg(test)]
    pub(crate) fn captured_live_for(cmd: &'static str) -> Self {
        let mut display = Self::captured_for(cmd);
        display.live = true;
        display
    }

    /// A live display that keeps the bytes it writes, on a terminal whose
    /// size `measure` says, for tests.
    #[cfg(test)]
    fn on_terminal(measure: fn() -> Option<(usize, usize)>) -> Self {
        let mut display = Self::captured_live_for("swl ls");
        display.out = Out::Terminal(Default::default());
        display.measure = measure;
        display
    }

    /// The bytes written since the last call, of [`Display::on_terminal`].
    #[cfg(test)]
    fn written(&mut self) -> String {
        match &mut self.out {
            Out::Terminal(text) => std::mem::take(&mut *text.lock().unwrap()),
            _ => String::new(),
        }
    }

    /// What [`Display::on_terminal`] writes to, kept past the display.
    #[cfg(test)]
    fn terminal(&self) -> std::sync::Arc<std::sync::Mutex<String>> {
        match &self.out {
            Out::Terminal(text) => text.clone(),
            _ => panic!("not on a terminal"),
        }
    }

    /// The lines so far, for tests.
    #[cfg(test)]
    pub(crate) fn lines(&self) -> Vec<String> {
        match &self.out {
            Out::Captured(lines) => lines.lock().unwrap().clone(),
            Out::Stdout | Out::Terminal(_) => Vec::new(),
        }
    }

    /// A line, styled, where the run's own lines go.
    fn emit(&mut self, line: &str) {
        match &mut self.out {
            Out::Stdout => {
                let _ = writeln!(anstream::stdout(), "{line}");
            }
            #[cfg(test)]
            Out::Captured(lines) => lines
                .lock()
                .unwrap()
                .push(anstream::adapter::strip_str(line).to_string()),
            #[cfg(test)]
            Out::Terminal(text) => {
                let mut text = text.lock().unwrap();
                text.push_str(line);
                text.push('\n');
            }
        }
    }

    /// A line of the run about the row `name`: `<cmd>: <name>: <text>`, the
    /// text in `tone`.
    pub(crate) fn note_line(&self, name: &str, tone: Tone, text: &str) -> String {
        style::line(&format!("{}: {name}", self.cmd), tone, text)
    }

    /// A line of the run about all its rows: `<cmd>: <text>`, the text in
    /// `tone`.
    pub(crate) fn line(&self, tone: Tone, text: &str) -> String {
        style::line(self.cmd, tone, text)
    }

    /// Whether it is the live display, on a terminal.
    pub(crate) fn live(&self) -> bool {
        self.live
    }

    /// Lines for the log; plain, written at once.
    pub(crate) fn log(&mut self, lines: &[String]) {
        self.log.extend(lines.iter().cloned());
        if !self.live {
            lines.iter().for_each(|l| self.emit(l));
        }
    }

    /// Plain: `<cmd>: <text>`, what the run follows, said once. Live:
    /// nothing, the header says it.
    pub(crate) fn begin(&mut self, text: &str) {
        if self.live || self.begun {
            return;
        }
        self.begun = true;
        let line = style::line(self.cmd, Tone::Plain, text);
        self.emit(&line);
    }

    /// Live: `header`, the line of what the run is `doing` now, and `body`
    /// under it, redrawn. Plain: nothing.
    pub(crate) fn screen(&mut self, header: &str, body: &[String], doing: &str) {
        if !self.live {
            return;
        }
        let size = self.terminal_size();
        let status = self.status_line(doing);
        let frame = self.screen_frame(header, &status, body, size, style::stdout_colored());
        self.draw(&frame);
    }

    /// The spinner, turning each [`TICK`], and what the run is `doing`.
    fn status_line(&self, doing: &str) -> String {
        let turn = (self.made.elapsed().as_millis() / TICK.as_millis()) as usize;
        format!("{} {doing}", SPINNER[turn % SPINNER.len()])
    }

    /// The live frame for a terminal of `rows_n` rows and `cols` columns:
    /// the `header`, the `status` line, the `body`, then the last lines of the
    /// log that fit; each line shorter than the terminal (cut,
    /// its links kept, else unstyled, when it is not), so that drawing it
    /// from the top does not scroll. A body taller than that is cut, saying
    /// how many lines are not shown.
    fn screen_frame(
        &self,
        header: &str,
        status: &str,
        body: &[String],
        (rows_n, cols): (usize, usize),
        colour: bool,
    ) -> Vec<String> {
        let mut frame = vec![fit(header, cols), fit(status, cols)];
        let mut body: Vec<String> = body
            .iter()
            .map(|l| match colour && width(l) < cols {
                true => l.clone(),
                false => fit(l, cols),
            })
            .collect();
        let fits = rows_n.saturating_sub(3);
        if body.len() > fits {
            let shown = fits.saturating_sub(1);
            let more = format!("  … {} more", body.len() - shown);
            body.truncate(shown);
            if fits > 0 {
                body.push(fit(&more, cols));
            }
        }
        frame.extend(body);
        let room = rows_n.saturating_sub(frame.len() + 2);
        let tail = &self.log[self.log.len().saturating_sub(room)..];
        if !tail.is_empty() {
            frame.push(String::new());
            frame.extend(tail.iter().map(|l| {
                let l = fit(l, cols);
                match colour {
                    true => paint(DIM, l),
                    false => l,
                }
            }));
        }
        // A terminal too short even for the header and the status line.
        frame.truncate(rows_n.saturating_sub(1));
        frame
    }

    /// Draws `frame` at the top of the screen, over the one drawn last,
    /// and clears what is below it; the first time, in the alternate
    /// screen, which the terminal clears as it enters it. From the top
    /// rather than back over the last frame, so that the picture stays put
    /// also after something else wrote to the terminal. Without the
    /// terminal's line wrap while drawing, so that a line wider than [`fit`]
    /// reckons (wide characters) is cut there rather than taking two lines.
    fn draw(&mut self, frame: &[String]) {
        if !self.alternate && matches!(self.out, Out::Stdout) {
            leave_alternate_on_signal();
        }
        let text = self.drawing(frame);
        #[cfg(test)]
        if let Out::Captured(lines) = &mut self.out {
            lines.lock().unwrap().extend(
                frame
                    .iter()
                    .map(|l| anstream::adapter::strip_str(l).to_string()),
            );
        }
        self.write_raw(&text);
    }

    /// The bytes that [`Display::draw`] writes.
    fn drawing(&mut self, frame: &[String]) -> String {
        let mut text = String::new();
        if !self.alternate {
            self.alternate = true;
            text.push_str(ENTER_ALTERNATE);
        }
        text.push_str("\x1b[?7l\x1b[H");
        for l in frame {
            text.push_str(l);
            text.push_str("\x1b[K\n");
        }
        text.push_str("\x1b[J\x1b[?7h");
        text
    }

    /// Back to the normal screen, if a frame was drawn in the alternate one.
    fn leave_alternate(&mut self) {
        if self.alternate {
            self.alternate = false;
            self.write_raw(LEAVE_ALTERNATE);
            if matches!(self.out, Out::Stdout) {
                IN_ALTERNATE.store(false, Ordering::SeqCst);
            }
        }
    }

    /// `text` as it is, to a terminal; nothing elsewhere.
    fn write_raw(&mut self, text: &str) {
        match &mut self.out {
            Out::Stdout => {
                let mut stdout = std::io::stdout();
                let _ = stdout.write_all(text.as_bytes());
                let _ = stdout.flush();
            }
            #[cfg(test)]
            Out::Captured(_) => {}
            #[cfg(test)]
            Out::Terminal(written) => written.lock().unwrap().push_str(text),
        }
    }

    /// The end: live, back on the normal screen, every line of the log;
    /// then `<cmd>: <header>` and `body`, the summary.
    pub(crate) fn finish_with(&mut self, header: &str, body: &[String]) {
        if self.live {
            self.leave_alternate();
            let log = std::mem::take(&mut self.log);
            log.iter().for_each(|l| self.emit(l));
        }
        let header = style::line(self.cmd, Tone::Plain, header);
        self.emit("");
        self.emit(&header);
        for l in body {
            self.emit(l);
        }
    }

    /// The terminal's rows and columns now: a frame cut to a size it had
    /// before a resize would be wider or taller than it, and the terminal
    /// would wrap and scroll its lines, leaving copies above the next frame.
    fn terminal_size(&self) -> (usize, usize) {
        (self.measure)().unwrap_or((24, 80))
    }
}

/// A run that ends with an error leaves no terminal in the alternate screen.
impl Drop for Display {
    fn drop(&mut self) {
        self.leave_alternate();
    }
}

/// Enters the alternate screen, saving the cursor; the terminal clears it.
const ENTER_ALTERNATE: &str = "\x1b[?1049h";

/// Back to the normal screen and its cursor, line wrap on: a signal may
/// come while a frame is drawn without it.
const LEAVE_ALTERNATE: &str = "\x1b[?1049l\x1b[?7h";

/// Whether a live display on stdout is in the alternate screen, for
/// [`on_signal`].
static IN_ALTERNATE: AtomicBool = AtomicBool::new(false);

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;

unsafe extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
    fn raise(signum: i32) -> i32;
    fn write(fd: i32, buf: *const std::ffi::c_void, count: usize) -> isize;
}

/// Marks stdout as in the alternate screen and, once per process, makes
/// SIGINT (Ctrl-C) and SIGTERM leave it before they end the process as
/// they would have; a signal the process ignores stays ignored.
fn leave_alternate_on_signal() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    IN_ALTERNATE.store(true, Ordering::SeqCst);
    INSTALLED.call_once(|| {
        for sig in [SIGINT, SIGTERM] {
            let handler = on_signal as extern "C" fn(i32) as usize;
            // SAFETY: on_signal does only async-signal-safe things: an
            // atomic load, write(2), signal(2) and raise(3).
            if unsafe { signal(sig, handler) } == SIG_IGN {
                unsafe { signal(sig, SIG_IGN) };
            }
        }
    });
}

extern "C" fn on_signal(sig: i32) {
    if IN_ALTERNATE.load(Ordering::SeqCst) {
        // SAFETY: a static string; a failed write leaves nothing to do.
        unsafe { write(1, LEAVE_ALTERNATE.as_ptr().cast(), LEAVE_ALTERNATE.len()) };
    }
    // SAFETY: back to the default action, which the raised signal then
    // takes once this handler returns.
    unsafe {
        signal(sig, SIG_DFL);
        raise(sig);
    }
}

/// The rows and columns of the controlling terminal, as `stty size` says.
pub(crate) fn terminal_size() -> Option<(usize, usize)> {
    let tty = std::fs::File::open("/dev/tty").ok()?;
    let out = Command::new("stty")
        .arg("size")
        .stdin(tty)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut it = text.split_whitespace().map(str::parse::<usize>);
    match (it.next(), it.next()) {
        (Some(Ok(rows)), Some(Ok(cols))) if rows > 0 && cols > 0 => Some((rows, cols)),
        _ => None,
    }
}

/// `line` with its links but no other styles ([`links_only`]), cut to fit
/// in `cols` columns (one left free, so that the terminal does not wrap
/// it), as [`width`] measures them.
fn fit(line: &str, cols: usize) -> String {
    links_only(line, Some(cols.saturating_sub(1)))
}

/// A piece of a line: an escape sequence, or a character shown.
#[derive(Debug, PartialEq, Eq)]
enum Piece<'a> {
    Escape(&'a str),
    Shown(char),
}

/// The pieces of `line`: CSI sequences (`ESC [ … final byte`), OSC ones
/// (`ESC ] …` up to BEL or `ESC \`), other two-byte escapes; an escape
/// that does not end is one to the end of the line.
fn pieces(line: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if c != '\x1b' {
            out.push(Piece::Shown(c));
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let end = match rest[1..].chars().next() {
            Some('[') => rest[2..]
                .find(|c: char| ('\x40'..='\x7e').contains(&c))
                .map(|i| 2 + i + 1),
            Some(']') => {
                let bel = rest.find('\x07').map(|i| i + 1);
                let st = rest.find("\x1b\\").map(|i| i + 2);
                match (bel, st) {
                    (Some(b), Some(s)) => Some(b.min(s)),
                    (b, s) => b.or(s),
                }
            }
            Some(c) => Some(1 + c.len_utf8()),
            None => None,
        }
        .unwrap_or(rest.len());
        out.push(Piece::Escape(&rest[..end]));
        rest = &rest[end..];
    }
    out
}

/// The underline that [`style::hyperlink`] puts around a link's text, on
/// and off.
const UNDERLINE: &str = "\x1b[4m";
const NO_UNDERLINE: &str = "\x1b[24m";

/// `line` without styles, but its OSC 8 links (and their underline), so
/// that an MR stays clickable; cut to `room` columns when given, never
/// inside an escape sequence, closing a link (and its underline) that the
/// cut leaves open.
fn links_only(line: &str, room: Option<usize>) -> String {
    let (mut out, mut used, mut open, mut underline) = (String::new(), 0, false, false);
    for piece in pieces(line) {
        match piece {
            Piece::Escape(e) if e.starts_with("\x1b]8;") => {
                // `ESC ] 8 ; params ; URI ST`: an empty URI closes the link.
                let uri = e
                    .trim_end_matches(['\x07', '\\'])
                    .trim_end_matches('\x1b')
                    .splitn(3, ';')
                    .nth(2)
                    .unwrap_or("");
                open = !uri.is_empty();
                out.push_str(e);
            }
            Piece::Escape(e @ (UNDERLINE | NO_UNDERLINE)) => {
                underline = e == UNDERLINE;
                out.push_str(e);
            }
            Piece::Escape(_) => {}
            Piece::Shown(c) => {
                let w = width(c.encode_utf8(&mut [0; 4]));
                if room.is_some_and(|room| used + w > room) {
                    break;
                }
                used += w;
                out.push(c);
            }
        }
    }
    if underline {
        out.push_str(NO_UNDERLINE);
    }
    if open {
        out.push_str("\x1b]8;;\x1b\\");
    }
    out
}

/// `45s`, `3m05s`, `1h02m`.
pub(crate) fn duration_text(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_as_seconds_minutes_or_hours() {
        assert_eq!(duration_text(Duration::from_secs(45)), "45s");
        assert_eq!(duration_text(Duration::from_secs(185)), "3m05s");
        assert_eq!(duration_text(Duration::from_secs(3720)), "1h02m");
    }

    #[test]
    fn links_stay_whole_and_closed_however_a_line_is_cut() {
        let link = |text: &str| style::hyperlink("https://f/pulls/12", text);
        let line = format!(
            "{} {} waits",
            paint(crate::style::BOLD, "swl bump:"),
            link("swan-lake#12")
        );
        // Uncut: the link as it was, the other styles gone.
        assert_eq!(
            links_only(&line, None),
            format!("swl bump: {} waits", link("swan-lake#12"))
        );
        // Every cut: never inside an escape, the link closed, the text the
        // plain text's start.
        let plain = anstream::adapter::strip_str(&line).to_string();
        for room in 0..=plain.len() + 1 {
            let cut = links_only(&line, Some(room));
            let shown = anstream::adapter::strip_str(&cut).to_string();
            assert_eq!(shown, plain[..room.min(plain.len())], "{room}");
            let pieces = pieces(&cut);
            let opened = pieces
                .iter()
                .filter(|p| **p == Piece::Escape("\x1b]8;;https://f/pulls/12\x1b\\"))
                .count();
            let closed = pieces
                .iter()
                .filter(|p| **p == Piece::Escape("\x1b]8;;\x1b\\"))
                .count();
            assert_eq!(opened, closed, "{room}: {cut:?}");
            assert_eq!(
                cut.matches(UNDERLINE).count(),
                cut.matches(NO_UNDERLINE).count(),
                "{room}: {cut:?}"
            );
        }
        assert_eq!(
            links_only(&line, Some(13)),
            format!("swl bump: {}", link("swa"))
        );
        // A BEL-ended link, and an escape that does not end, are pieces.
        assert_eq!(
            pieces("a\x1b]8;;u\x07b\x1b[1"),
            [
                Piece::Shown('a'),
                Piece::Escape("\x1b]8;;u\x07"),
                Piece::Shown('b'),
                Piece::Escape("\x1b[1"),
            ]
        );
    }

    fn rows(n: usize) -> Vec<String> {
        (1..=n).map(|n| format!("  a#{n}  queued")).collect()
    }

    #[test]
    fn the_live_frame_stays_shorter_than_the_terminal() {
        let mut d = Display::captured_for("swl ls");
        d.log(&["swl ls: a#1".into(), "└─ waits for nobody: CI".into()]);
        let frame = d.screen_frame("swl ls: header", "⠋ reading", &rows(10), (7, 80), false);
        assert_eq!(
            frame,
            [
                "swl ls: header",
                "⠋ reading",
                "  a#1  queued",
                "  a#2  queued",
                "  a#3  queued",
                "  … 7 more",
            ]
        );
        // Room left: the last lines of the log under the body.
        let frame = d.screen_frame("h", "⠙ next look in 7s", &rows(2), (7, 80), false);
        assert_eq!(frame.len(), 6, "{frame:?}");
        assert_eq!(frame[1], "⠙ next look in 7s");
        assert_eq!(frame[5], "└─ waits for nobody: CI");
        assert_eq!(d.screen_frame("h", "⠋", &rows(10), (2, 80), false).len(), 1);
    }

    #[test]
    fn each_frame_is_drawn_from_the_top_of_the_alternate_screen_entered_once() {
        let mut d = Display::captured_for("swl ls");
        let frame = ["header".to_string(), "  a#1  queued".to_string()];
        assert_eq!(
            d.drawing(&frame),
            "\x1b[?1049h\x1b[?7l\x1b[Hheader\x1b[K\n  a#1  queued\x1b[K\n\x1b[J\x1b[?7h"
        );
        assert_eq!(
            d.drawing(&frame[..1]),
            "\x1b[?7l\x1b[Hheader\x1b[K\n\x1b[J\x1b[?7h"
        );
    }

    #[test]
    fn the_summary_comes_on_the_normal_screen_after_the_frames() {
        let mut d = Display::on_terminal(|| Some((12, 80)));
        d.log(&["swl ls: a#1".into()]);
        d.screen("header", &rows(1), "reading");
        assert!(d.written().starts_with(ENTER_ALTERNATE));
        d.finish_with("after 1m00s:", &rows(1));
        let written = d.written();
        let summary = written
            .strip_prefix(LEAVE_ALTERNATE)
            .unwrap_or_else(|| panic!("{written:?}"));
        assert!(!summary.contains("\x1b[?1049"), "{summary:?}");
        assert!(summary.starts_with("swl ls: a#1\n"), "{summary:?}");
        let terminal = d.terminal();
        drop(d);
        assert_eq!(*terminal.lock().unwrap(), "", "left once");
    }

    #[test]
    fn a_live_display_dropped_before_its_end_leaves_the_alternate_screen() {
        let mut d = Display::on_terminal(|| Some((12, 80)));
        let terminal = d.terminal();
        d.screen("header", &[], "waiting");
        assert!(d.written().starts_with(ENTER_ALTERNATE));
        drop(d);
        assert_eq!(*terminal.lock().unwrap(), LEAVE_ALTERNATE);

        let d = Display::on_terminal(|| Some((12, 80)));
        let terminal = d.terminal();
        drop(d);
        assert_eq!(*terminal.lock().unwrap(), "", "no frame, nothing to leave");
    }

    #[test]
    fn a_plain_display_says_what_it_follows_then_the_lines_then_the_summary() {
        let mut d = Display::captured_for("swl ls");
        d.begin("following a#1");
        d.screen("header", &rows(1), "reading");
        d.begin("following a#1");
        d.log(&["swl ls: a#1".into(), "└─ waits for nobody: CI".into()]);
        d.finish_with("after 1m20s:", &["  a#1  landed".into()]);
        assert_eq!(
            d.lines(),
            [
                "swl ls: following a#1",
                "swl ls: a#1",
                "└─ waits for nobody: CI",
                "",
                "swl ls: after 1m20s:",
                "  a#1  landed",
            ]
        );
    }

    /// A terminal of `rows` by `cols` as far as the live display drives
    /// it: text, newlines and the cursor moves and erases it writes. It
    /// wraps a line too wide whatever the line-wrap mode, as a terminal
    /// that reflows its lines on a resize does; a line scrolled off the
    /// top goes to `history`, where a redraw cannot erase it.
    struct Screen {
        rows: usize,
        cols: usize,
        lines: Vec<Vec<char>>,
        history: Vec<String>,
        at: (usize, usize),
    }

    impl Screen {
        fn new((rows, cols): (usize, usize)) -> Self {
            Self {
                rows,
                cols,
                lines: vec![Vec::new(); rows],
                history: Vec::new(),
                at: (0, 0),
            }
        }

        fn resize(&mut self, (rows, cols): (usize, usize)) {
            self.lines.resize(rows, Vec::new());
            self.lines.iter_mut().for_each(|l| l.truncate(cols));
            self.at = (self.at.0.min(rows - 1), self.at.1.min(cols));
            (self.rows, self.cols) = (rows, cols);
        }

        fn newline(&mut self) {
            self.at.1 = 0;
            if self.at.0 + 1 < self.rows {
                self.at.0 += 1;
                return;
            }
            let top = self.lines.remove(0);
            self.history.push(top.into_iter().collect());
            self.lines.push(Vec::new());
        }

        fn write(&mut self, text: &str) {
            for piece in pieces(text) {
                match piece {
                    Piece::Escape("\x1b[2J") => self.lines.iter_mut().for_each(Vec::clear),
                    Piece::Escape("\x1b[H") => self.at = (0, 0),
                    Piece::Escape("\x1b[K") => self.lines[self.at.0].truncate(self.at.1),
                    Piece::Escape("\x1b[J") => {
                        self.lines[self.at.0].truncate(self.at.1);
                        self.lines[self.at.0 + 1..].iter_mut().for_each(Vec::clear);
                    }
                    Piece::Escape(_) => {}
                    Piece::Shown('\n') => self.newline(),
                    Piece::Shown(c) => {
                        if self.at.1 == self.cols {
                            self.newline();
                        }
                        let line = &mut self.lines[self.at.0];
                        if line.len() <= self.at.1 {
                            line.resize(self.at.1 + 1, ' ');
                        }
                        line[self.at.1] = c;
                        self.at.1 += 1;
                    }
                }
            }
        }

        /// The rows shown, without trailing blank ones.
        fn shown(&self) -> Vec<String> {
            let mut shown: Vec<String> = self.lines.iter().map(|l| l.iter().collect()).collect();
            while shown.last().is_some_and(String::is_empty) {
                shown.pop();
            }
            shown
        }
    }

    #[test]
    fn a_frame_after_the_terminal_narrows_fits_it_and_leaves_no_stale_lines() {
        thread_local! {
            static SIZE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((12, 120)) };
        }
        let mut d = Display::on_terminal(|| Some(SIZE.get()));
        let rows: Vec<String> = (1..=4)
            .map(|n| {
                let wait = "waiting for CI against the locked common MR ".repeat(3);
                format!("  swan-lake#{n}  waits: nobody  {wait}")
            })
            .collect();
        let header = "swl ls: every workspace, looking every 10s; no deadline";
        d.log(&["swl ls: a run's line, long enough to wrap at forty columns".into()]);
        let mut screen = Screen::new(SIZE.get());
        d.screen(header, &rows, "next look in 7s");
        screen.write(&d.written());
        assert!(screen.history.is_empty(), "{:?}", screen.history);
        assert!(
            screen.shown().iter().any(|l| l.len() > 40),
            "{:?}",
            screen.shown()
        );

        // Narrower and shorter: the next tick draws for the new size. Every
        // line drawn is erased by the one after, none wraps or scrolls, and
        // the header is on the screen once.
        SIZE.set((8, 40));
        screen.resize(SIZE.get());
        for _ in 0..3 {
            d.screen(header, &rows, "next look in 6s");
            let drawn = d.written();
            screen.write(&drawn);
            let shown = screen.shown();
            assert!(screen.history.is_empty(), "{:?}", screen.history);
            assert_eq!(shown.len(), drawn.matches("\x1b[K\n").count(), "{shown:?}");
            assert!(shown.len() < 8, "{shown:?}");
            assert!(shown.iter().all(|l| l.chars().count() < 40), "{shown:?}");
            assert_eq!(shown[0], header[..39]);
            let headers = shown.iter().filter(|l| l.starts_with("swl ls: every"));
            assert_eq!(headers.count(), 1, "{shown:?}");
        }

        // Wider again: the frame takes the room back.
        SIZE.set((12, 120));
        screen.resize(SIZE.get());
        d.screen(header, &rows, "next look in 5s");
        screen.write(&d.written());
        assert!(screen.history.is_empty(), "{:?}", screen.history);
        assert_eq!(screen.shown()[0], header);
    }
}
