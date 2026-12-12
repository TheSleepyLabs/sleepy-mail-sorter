//! Terminal look (The Sleepy Labs colours) and prompts.
//!
//! Rule: a prompt is only ever shown when both stdin and stdout are a terminal. Otherwise
//! the caller gets a `NeedsInput` error that names the flag to use, and the program exits
//! with code 2 instead of hanging.

use console::Style;
use dialoguer::theme::ColorfulTheme;
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};

static COLOR: AtomicBool = AtomicBool::new(false);
static VERBOSE: AtomicBool = AtomicBool::new(false);
static QUIET: AtomicBool = AtomicBool::new(false);

const LILAC: (u8, u8, u8) = (0xb7, 0x94, 0xff);
const MIST: (u8, u8, u8) = (0xb7, 0xa8, 0xd6);
const MOON: (u8, u8, u8) = (0xf3, 0xec, 0xff);
const EMBER: (u8, u8, u8) = (0xf5, 0xb6, 0x5a);
const DEEP: (u8, u8, u8) = (0x8b, 0x5c, 0xf6);
const GREEN: (u8, u8, u8) = (0x10, 0xb9, 0x81);

/// An error that means "I needed an answer but there is no terminal to ask in".
#[derive(Debug)]
pub struct NeedsInput(pub String);

impl std::fmt::Display for NeedsInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for NeedsInput {}

pub fn init(no_color_flag: bool, verbose: bool) {
    let want = !no_color_flag
        && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
        && std::io::stdout().is_terminal();
    COLOR.store(want, Ordering::Relaxed);
    console::set_colors_enabled(want);
    console::set_colors_enabled_stderr(want && std::io::stderr().is_terminal());
    VERBOSE.store(verbose, Ordering::Relaxed);
}

/// Scheduled runs print nothing except errors (their output goes to the log instead).
pub fn set_quiet(q: bool) {
    QUIET.store(q, Ordering::Relaxed);
}
pub fn is_quiet() -> bool {
    QUIET.load(Ordering::Relaxed)
}
pub fn is_verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}
pub fn color_on() -> bool {
    COLOR.load(Ordering::Relaxed)
}

/// True when we can ask the user something.
pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn paint(rgb: (u8, u8, u8), bold: bool, s: &str) -> String {
    if !color_on() {
        return s.to_string();
    }
    let b = if bold { "1;" } else { "" };
    format!("\x1b[{b}38;2;{};{};{}m{s}\x1b[0m", rgb.0, rgb.1, rgb.2)
}

pub fn lilac(s: &str) -> String {
    paint(LILAC, false, s)
}
pub fn lilac_bold(s: &str) -> String {
    paint(LILAC, true, s)
}
pub fn mist(s: &str) -> String {
    paint(MIST, false, s)
}
pub fn moon(s: &str) -> String {
    paint(MOON, false, s)
}
pub fn moon_bold(s: &str) -> String {
    paint(MOON, true, s)
}
pub fn ember(s: &str) -> String {
    paint(EMBER, false, s)
}
pub fn deep(s: &str) -> String {
    paint(DEEP, false, s)
}
pub fn green(s: &str) -> String {
    paint(GREEN, false, s)
}

pub fn say(s: &str) {
    if !is_quiet() {
        println!("{s}");
    }
}

pub fn blank() {
    say("");
}

pub fn rule() {
    say(&deep(&"-".repeat(66)));
}

pub fn header() {
    say("");
    say(&format!(
        "{} {} {}",
        lilac_bold("The Sleepy Labs"),
        deep("//"),
        moon_bold("Sleepy Mail Sorter")
    ));
    rule();
}

/// "Step 2 of 6 · Connect your account"
pub fn step(n: usize, total: usize, title: &str) {
    say("");
    say(&format!(
        "{} {}",
        lilac_bold(&format!("Step {n} of {total} \u{b7}")),
        moon_bold(title)
    ));
    rule();
}

pub fn heading(title: &str) {
    say("");
    say(&lilac_bold(title));
}

pub fn ok(msg: &str) {
    say(&format!("{} {}", green("\u{2713}"), moon(msg)));
}

pub fn info(msg: &str) {
    say(&mist(msg));
}

pub fn warn(msg: &str) {
    if is_quiet() {
        eprintln!("Warning: {msg}");
    } else {
        println!("{} {}", ember("!"), ember(msg));
    }
}

/// Debug detail for `--verbose`. Callers must never pass secrets here.
pub fn debug(msg: &str) {
    if is_verbose() {
        eprintln!("{}", mist(&format!("[debug] {msg}")));
    }
}

fn theme() -> ColorfulTheme {
    let lilac = Style::new().true_color(LILAC.0, LILAC.1, LILAC.2);
    let moon = Style::new().true_color(MOON.0, MOON.1, MOON.2);
    let mist = Style::new().true_color(MIST.0, MIST.1, MIST.2);
    let green = Style::new().true_color(GREEN.0, GREEN.1, GREEN.2);
    let ember = Style::new().true_color(EMBER.0, EMBER.1, EMBER.2);
    ColorfulTheme {
        defaults_style: mist.clone(),
        prompt_style: moon.clone().bold(),
        prompt_prefix: lilac.apply_to("?".to_string()),
        prompt_suffix: mist.apply_to(">".to_string()),
        success_prefix: green.apply_to("\u{2713}".to_string()),
        success_suffix: mist.apply_to("\u{b7}".to_string()),
        error_prefix: ember.apply_to("!".to_string()),
        error_style: ember,
        hint_style: mist.clone(),
        values_style: lilac.clone(),
        active_item_style: lilac.clone().bold(),
        inactive_item_style: moon,
        active_item_prefix: lilac.apply_to(">".to_string()),
        inactive_item_prefix: mist.apply_to(" ".to_string()),
        checked_item_prefix: green.apply_to("[x]".to_string()),
        unchecked_item_prefix: mist.apply_to("[ ]".to_string()),
        picked_item_prefix: lilac.apply_to(">".to_string()),
        unpicked_item_prefix: mist.apply_to(" ".to_string()),
    }
}

fn needs(what: &str, hint: &str) -> anyhow::Error {
    NeedsInput(format!(
        "I need an answer to \"{what}\" but this isn't an interactive terminal. {hint}"
    ))
    .into()
}

/// Yes/no question. `assume_yes` answers yes without asking (the `--yes` flag).
pub fn confirm(
    question: &str,
    default: bool,
    assume_yes: bool,
    hint: &str,
) -> anyhow::Result<bool> {
    if assume_yes {
        return Ok(true);
    }
    if !interactive() {
        return Err(needs(question, hint));
    }
    Ok(dialoguer::Confirm::with_theme(&theme())
        .with_prompt(question)
        .default(default)
        .interact()?)
}

pub fn input(question: &str, default: Option<&str>, hint: &str) -> anyhow::Result<String> {
    if !interactive() {
        return Err(needs(question, hint));
    }
    let t = theme();
    let mut p = dialoguer::Input::<String>::with_theme(&t).with_prompt(question);
    if let Some(d) = default {
        p = p.default(d.to_string());
    }
    Ok(p.interact_text()?.trim().to_string())
}

/// Hidden input (nothing is echoed).
pub fn password(question: &str, hint: &str) -> anyhow::Result<String> {
    if !interactive() {
        return Err(needs(question, hint));
    }
    Ok(dialoguer::Password::with_theme(&theme())
        .with_prompt(question)
        .interact()?)
}

pub fn select(
    question: &str,
    items: &[String],
    default: usize,
    hint: &str,
) -> anyhow::Result<usize> {
    if !interactive() {
        return Err(needs(question, hint));
    }
    Ok(dialoguer::Select::with_theme(&theme())
        .with_prompt(question)
        .items(items)
        .default(default)
        .interact()?)
}

pub fn multi_select(
    question: &str,
    items: &[String],
    checked: &[bool],
    hint: &str,
) -> anyhow::Result<Vec<usize>> {
    if !interactive() {
        return Err(needs(question, hint));
    }
    Ok(dialoguer::MultiSelect::with_theme(&theme())
        .with_prompt(question)
        .items_checked(items.iter().cloned().zip(checked.iter().copied()))
        .interact()?)
}

/// Wait for Enter (only in a terminal; returns straight away otherwise).
pub fn pause(msg: &str) -> anyhow::Result<()> {
    if !interactive() {
        return Ok(());
    }
    print!("{} ", mist(msg));
    use std::io::Write;
    std::io::stdout().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(())
}

pub fn progress_bar(len: u64, what: &str) -> indicatif::ProgressBar {
    if is_quiet() || !std::io::stderr().is_terminal() {
        return indicatif::ProgressBar::hidden();
    }
    let pb = indicatif::ProgressBar::new(len);
    let tmpl = if color_on() {
        "{msg} [{bar:32.magenta/blue}] {pos}/{len}"
    } else {
        "{msg} [{bar:32}] {pos}/{len}"
    };
    pb.set_style(
        indicatif::ProgressStyle::with_template(tmpl)
            .unwrap_or_else(|_| indicatif::ProgressStyle::default_bar())
            .progress_chars("=> "),
    );
    pb.set_message(what.to_string());
    pb
}

pub fn bytes_bar(len: u64, what: &str) -> indicatif::ProgressBar {
    if is_quiet() || !std::io::stderr().is_terminal() {
        return indicatif::ProgressBar::hidden();
    }
    let pb = indicatif::ProgressBar::new(len);
    pb.set_style(
        indicatif::ProgressStyle::with_template(
            "{msg} [{bar:32}] {bytes}/{total_bytes} ({bytes_per_sec}, {eta} left)",
        )
        .unwrap_or_else(|_| indicatif::ProgressStyle::default_bar())
        .progress_chars("=> "),
    );
    pb.set_message(what.to_string());
    pb
}

/// Human size, e.g. 2.5 GB.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Shorten text for a table cell (by characters, never splitting a UTF-8 character).
pub fn trim_to(s: &str, max: usize) -> String {
    let clean: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if clean.chars().count() <= max {
        clean
    } else {
        let mut out: String = clean.chars().take(max.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2_500_000_000), "2.5 GB");
        assert_eq!(human_bytes(1_400_000_000), "1.4 GB");
    }

    #[test]
    fn trimming_is_char_safe() {
        assert_eq!(trim_to("hello", 10), "hello");
        assert_eq!(trim_to("hello world, long", 8), "hello...");
        assert_eq!(trim_to("日本語日本語日本語", 5), "日本...");
        assert_eq!(trim_to("a\nb", 5), "a b");
    }

    #[test]
    fn no_prompt_without_terminal() {
        // Under `cargo test` stdin is not a terminal, so this must fail fast, not hang.
        if !interactive() {
            let e = confirm("Go?", true, false, "Use --yes.").unwrap_err();
            assert!(e.downcast_ref::<NeedsInput>().is_some());
            assert!(confirm("Go?", false, true, "").unwrap());
        }
    }
}
