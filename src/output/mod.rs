pub mod json;
pub mod table;

use std::io::IsTerminal;

use crate::aggregate::Report;
use crate::types::Warnings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Summary,
    Daily,
}

#[derive(Debug, Clone)]
pub struct Output {
    pub json: bool,
    pub color: bool,
    pub verbose: bool,
    pub breakdown: bool,
    pub by_project: bool,
    pub hidden: bool,
    pub date_format: crate::date_format::DateFormatter,
    pub decimal_places: u8,
}

/// `--no-color` > `--color` > `NO_COLOR` > `FORCE_COLOR` > config > is-a-tty. Never in JSON mode.
pub fn use_color(flag: Option<bool>, config: Option<bool>, json: bool, is_tty: bool) -> bool {
    if json {
        return false;
    }
    if let Some(f) = flag {
        return f;
    }
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if std::env::var_os("FORCE_COLOR").is_some() {
        return true;
    }
    config.unwrap_or(is_tty)
}

pub fn stdout_is_tty() -> bool {
    std::io::stdout().is_terminal()
}

impl Output {
    pub fn emit(&self, report: &Report, view: View, pricing_source: &str, warn: &Warnings) {
        if self.json {
            println!("{}", json::render(report, self, warn));
            return;
        }
        println!("{}", table::render(report, view, self));
        let lines = warn.lines();
        if !lines.is_empty() && (self.verbose || !warn.unknown_models.is_empty()) {
            for l in lines {
                if self.verbose || l.starts_with("no pricing") {
                    eprintln!("warning: {l}");
                }
            }
        }
        if self.verbose {
            eprintln!("pricing source: {pricing_source}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_precedence() {
        // Env-dependent branches are exercised without touching the process env:
        // flags and json dominate regardless of NO_COLOR/FORCE_COLOR.
        assert!(!use_color(Some(true), Some(true), true, true));
        assert!(!use_color(Some(false), Some(true), false, true));
        assert!(use_color(Some(true), Some(false), false, false));
        if std::env::var_os("NO_COLOR").is_none() && std::env::var_os("FORCE_COLOR").is_none() {
            assert!(use_color(None, Some(true), false, false));
            assert!(use_color(None, None, false, true));
            assert!(!use_color(None, None, false, false));
        }
    }
}
