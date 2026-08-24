use clap::{Args, Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "ccost",
    version,
    about = "Token usage and cost across Claude Code, Codex, Pi and omp"
)]
pub struct Cli {
    /// JSON output (schema v1)
    #[arg(long, global = true)]
    pub json: bool,

    /// Force colored output
    #[arg(long, global = true, conflicts_with = "no_color")]
    pub color: bool,

    /// Disable colored output
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Replace project names with dummy names (for screenshots)
    #[arg(short = 'd', long, global = true)]
    pub hidden: bool,

    /// Show warnings and pricing source on stderr
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// Never fetch pricing; use cache or the static table
    #[arg(long, global = true)]
    pub offline: bool,

    /// Show per-model sub-rows
    #[arg(short, long, global = true)]
    pub breakdown: bool,

    /// Only these projects (comma-separated); also adds a Project column
    #[arg(long, global = true, value_delimiter = ',')]
    pub project: Vec<String>,

    /// Only models whose name contains this text
    #[arg(long, global = true)]
    pub model: Option<String>,

    /// Only these agents: claude, codex, pi, omp, … (comma-separated)
    #[arg(long, global = true, value_delimiter = ',')]
    pub agent: Vec<String>,

    /// Start date, inclusive (YYYY-MM-DD, local)
    #[arg(long, global = true)]
    pub since: Option<String>,

    /// End date, inclusive (YYYY-MM-DD, local)
    #[arg(long, global = true)]
    pub until: Option<String>,

    /// Also run ccost on other machines over SSH and merge: every `Host` in ~/.ssh/config,
    /// or only the listed ones (comma-separated)
    #[arg(long, global = true, num_args = 0..=1, value_delimiter = ',', default_missing_value = "")]
    pub ssh: Option<Vec<String>>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Usage for today
    Today,
    /// Usage for yesterday
    Yesterday,
    /// Usage since Monday
    ThisWeek,
    /// Usage since the 1st of the month (default)
    ThisMonth,
    /// All recorded usage
    All,
    /// Per-day breakdown
    Daily(DailyArgs),
    /// Manage ~/.config/ccost/config.toml
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Args, Debug)]
pub struct DailyArgs {
    /// Number of most recent days to show
    #[arg(long, default_value_t = 7)]
    pub last: u32,
}

#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// Print the current configuration
    Show,
    /// Write a fresh commented configuration file
    Init,
    /// Set a value, e.g. `output.colored true` or `sources.pi.stores.omp ~/.omp/agent/sessions`
    Set { key: String, value: String },
}
