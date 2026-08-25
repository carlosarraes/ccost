use std::fs;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;

use anyhow::{Context, Result, anyhow};

use crate::aggregate::Report;
use crate::types::Warnings;

const CONNECT_TIMEOUT_SECS: u32 = 5;

/// Hosts to query: `[ssh] hosts` from the config when set, else every concrete `Host`
/// alias in `~/.ssh/config` (patterns with `*`/`?`/`!` skipped) minus `[ssh] exclude`.
pub fn config_hosts(cfg: &crate::config::SshConfig) -> Result<Vec<String>> {
    if !cfg.hosts.is_empty() {
        return Ok(cfg.hosts.clone());
    }
    let path = dirs::home_dir()
        .context("cannot determine home directory")?
        .join(".ssh")
        .join("config");
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok(parse_hosts(&text)
        .into_iter()
        .filter(|h| !cfg.exclude.contains(h))
        .collect())
}

pub fn parse_hosts(text: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line
            .strip_prefix("Host ")
            .or_else(|| line.strip_prefix("Host\t"))
        else {
            continue;
        };
        for h in rest.split_whitespace() {
            if !h.contains(['*', '?', '!']) && !hosts.contains(&h.to_string()) {
                hosts.push(h.to_string());
            }
        }
    }
    hosts
}

/// Run `ccost --json <args>` on every host in parallel and return (host, report-or-error).
pub fn fetch_reports(hosts: &[String], args: &[String]) -> Vec<(String, Result<Report>)> {
    let handles: Vec<_> = hosts
        .iter()
        .map(|host| {
            let host = host.clone();
            let args = args.to_vec();
            thread::spawn(move || {
                let result = run_remote(&host, &args);
                (host, result)
            })
        })
        .collect();
    handles
        .into_iter()
        .map(|h| h.join().expect("ssh worker panicked"))
        .collect()
}

fn run_remote(host: &str, args: &[String]) -> Result<Report> {
    // Non-interactive ssh shells often lack ~/.local/bin and ~/.cargo/bin on PATH.
    let remote_cmd = format!(
        "PATH=\"$HOME/.local/bin:$HOME/.cargo/bin:$PATH\" ccost --json {}",
        args.iter()
            .map(|a| shell_quote(a))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut child = Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            &format!("ConnectTimeout={CONNECT_TIMEOUT_SECS}"),
        ])
        .arg(host)
        .arg(&remote_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning ssh")?;
    let mut stdout = String::new();
    let mut stderr = String::new();
    child
        .stdout
        .take()
        .expect("piped")
        .read_to_string(&mut stdout)
        .ok();
    child
        .stderr
        .take()
        .expect("piped")
        .read_to_string(&mut stderr)
        .ok();
    let status = child.wait().context("waiting for ssh")?;
    if !status.success() {
        let detail = stderr.lines().last().unwrap_or("").trim();
        return Err(match status.code() {
            Some(127) => anyhow!("ccost not installed (try `just deploy {host}`)"),
            Some(255) => anyhow!("ssh failed: {detail}"),
            _ => anyhow!("{detail}"),
        });
    }
    crate::output::json::parse(&stdout).with_context(|| "unparseable ccost output".to_string())
}

fn shell_quote(s: &str) -> String {
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.,=/:".contains(&b))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Merge remote reports into `local`, recording failures as warnings.
pub fn merge_into(local: &mut Report, results: Vec<(String, Result<Report>)>, warn: &mut Warnings) {
    for (host, result) in results {
        match result {
            Ok(mut report) => {
                report.set_host(&host);
                local.merge(report);
            }
            Err(e) => warn.fail(format!("{host}: {e:#}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_concrete_hosts_only() {
        let text = "Host zapsign\n  HostName 1.2.3.4\n\nHost rbpi mac\n\nHost *\n  ServerAliveInterval 60\nHost mac zapsign\n";
        assert_eq!(parse_hosts(text), vec!["zapsign", "rbpi", "mac"]);
    }

    #[test]
    fn quotes_unsafe_args() {
        assert_eq!(shell_quote("--since=2026-08-01"), "--since=2026-08-01");
        assert_eq!(shell_quote("a b'c"), "'a b'\\''c'");
    }
}
