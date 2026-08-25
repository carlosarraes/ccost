use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::pricing::Rates;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub output: OutputConfig,
    pub pricing: PricingConfig,
    pub sources: SourcesConfig,
    pub ssh: SshConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SshConfig {
    /// Hosts for `--ssh`; empty = every concrete `Host` in ~/.ssh/config.
    pub hosts: Vec<String>,
    /// Aliases never queried (git servers and the like).
    pub exclude: Vec<String>,
}

impl Default for SshConfig {
    fn default() -> Self {
        Self {
            hosts: Vec::new(),
            exclude: vec![
                "github.com".into(),
                "gitlab.com".into(),
                "bitbucket.org".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    /// `None` = decide from NO_COLOR/FORCE_COLOR/tty.
    pub colored: Option<bool>,
    pub date_format: String,
    pub decimal_places: u8,
    pub breakdown: bool,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            colored: None,
            date_format: "yyyy-mm-dd".into(),
            decimal_places: 2,
            breakdown: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PricingConfig {
    pub live: bool,
    pub cache_ttl_hours: u64,
    /// Keyed by raw model or `[store] model`; USD per million tokens.
    pub overrides: HashMap<String, Rates>,
}

impl Default for PricingConfig {
    fn default() -> Self {
        Self {
            live: true,
            cache_ttl_hours: 24,
            overrides: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SourcesConfig {
    pub claude: bool,
    pub codex: bool,
    pub pi: bool,
    pub paths: SourcePaths,
    /// Extra Pi-format stores: name → sessions directory. `omp` defaults to `~/.omp/agent/sessions`.
    pub stores: HashMap<String, String>,
}

impl Default for SourcesConfig {
    fn default() -> Self {
        let mut stores = HashMap::new();
        stores.insert("omp".to_string(), "~/.omp/agent/sessions".to_string());
        Self {
            claude: true,
            codex: true,
            pi: true,
            paths: SourcePaths::default(),
            stores,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourcePaths {
    pub claude: Option<Vec<String>>,
    pub codex: Option<String>,
    pub pi: Option<String>,
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        let home = dirs::home_dir().context("cannot determine home directory")?;
        Ok(home.join(".config").join("ccost").join("config.toml"))
    }

    /// Missing file → defaults (nothing is written until `config init`/`set`).
    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Self =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        crate::date_format::DateFormatter::new(&cfg.output.date_format)?;
        Ok(cfg)
    }

    pub fn save(&self) -> Result<PathBuf> {
        let path = Self::path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::write(&path, self.to_commented_toml()?)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(path)
    }

    pub fn to_commented_toml(&self) -> Result<String> {
        let body = toml::to_string_pretty(self)?;
        Ok(format!(
            "# ccost configuration\n\
             #\n\
             # [output]  colored: true|false (unset = auto), date_format: yyyy-mm-dd|dd-mm-yyyy|mm-dd-yyyy,\n\
             #           decimal_places, breakdown (per-model sub-rows)\n\
             # [pricing] live: fetch LiteLLM prices (cached cache_ttl_hours); overrides.\"model\" = {{ input, output, cache_write, cache_read }} USD/Mtok\n\
             # [sources] claude/codex/pi: enable readers; paths.*: custom data dirs; stores.<name>: extra Pi-format stores (omp)\n\
             # [ssh]     hosts: machines for --ssh (empty = all concrete Hosts in ~/.ssh/config); exclude: aliases to skip\n\
             # Command-line flags override these values.\n\n{body}"
        ))
    }

    pub fn set_value(&mut self, key: &str, value: &str) -> Result<()> {
        let parse_bool = |v: &str| {
            v.parse::<bool>()
                .with_context(|| format!("expected true/false, got '{v}'"))
        };
        match key {
            "output.colored" => self.output.colored = Some(parse_bool(value)?),
            "output.date_format" => {
                crate::date_format::DateFormatter::new(value)?;
                self.output.date_format = value.to_lowercase();
            }
            "output.decimal_places" => {
                let n: u8 = value
                    .parse()
                    .with_context(|| format!("expected 0-10, got '{value}'"))?;
                if n > 10 {
                    bail!("decimal_places must be 0-10");
                }
                self.output.decimal_places = n;
            }
            "output.breakdown" => self.output.breakdown = parse_bool(value)?,
            "pricing.live" => self.pricing.live = parse_bool(value)?,
            "pricing.cache_ttl_hours" => {
                self.pricing.cache_ttl_hours = value
                    .parse()
                    .with_context(|| format!("expected hours, got '{value}'"))?
            }
            "sources.claude" => self.sources.claude = parse_bool(value)?,
            "sources.codex" => self.sources.codex = parse_bool(value)?,
            "sources.pi" => self.sources.pi = parse_bool(value)?,
            "sources.paths.claude" => {
                self.sources.paths.claude =
                    Some(value.split(',').map(|s| s.trim().to_string()).collect())
            }
            "sources.paths.codex" => self.sources.paths.codex = Some(value.to_string()),
            "sources.paths.pi" => self.sources.paths.pi = Some(value.to_string()),
            "ssh.hosts" => self.ssh.hosts = split_list(value),
            "ssh.exclude" => self.ssh.exclude = split_list(value),
            _ => match key.strip_prefix("sources.stores.") {
                Some(name) if !name.is_empty() => {
                    self.sources
                        .stores
                        .insert(name.to_string(), value.to_string());
                }
                _ => bail!(
                    "unknown key '{key}'. Valid keys: output.colored, output.date_format, output.decimal_places, output.breakdown, \
                     pricing.live, pricing.cache_ttl_hours, sources.claude, sources.codex, sources.pi, \
                     sources.paths.claude, sources.paths.codex, sources.paths.pi, sources.stores.<name>, \
                     ssh.hosts, ssh.exclude (comma-separated)"
                ),
            },
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_include_omp_store_and_roundtrip_through_toml() {
        let cfg = Config::default();
        assert_eq!(cfg.sources.stores["omp"], "~/.omp/agent/sessions");
        let text = cfg.to_commented_toml().unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.pricing.cache_ttl_hours, 24);
        assert_eq!(back.output.colored, None);
    }

    #[test]
    fn old_sections_are_ignored() {
        let cfg: Config = toml::from_str(
            "[currency]\ndefault_currency = \"EUR\"\n[timezone]\ntimezone = \"UTC\"\n",
        )
        .unwrap();
        assert!(cfg.sources.claude);
    }

    #[test]
    fn set_value_handles_dotted_keys() {
        let mut cfg = Config::default();
        cfg.set_value("output.colored", "true").unwrap();
        cfg.set_value("sources.stores.omp", "/x").unwrap();
        cfg.set_value("output.date_format", "DD-MM-YYYY").unwrap();
        assert_eq!(cfg.output.colored, Some(true));
        assert_eq!(cfg.sources.stores["omp"], "/x");
        assert_eq!(cfg.output.date_format, "dd-mm-yyyy");
        assert!(cfg.set_value("output.decimal_places", "11").is_err());
        assert!(cfg.set_value("nope", "1").is_err());
        assert!(cfg.set_value("output.date_format", "bogus").is_err());
    }
}
