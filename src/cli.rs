//! Command-line interface.

use crate::control::MAX_INFLIGHT_TIMEOUT_SECS;
use crate::exchange::Provider;
use crate::stream::Pacing;
use clap::{Args, Parser, Subcommand};
use std::ffi::OsString;
use std::path::PathBuf;

/// Record real LLM API exchanges and replay them deterministically.
#[derive(Debug, Parser)]
#[command(name = "retake", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run a command through the proxy, forwarding to the provider and recording every
    /// exchange to `_main.take`, or to one take per test when a test-runner plugin is
    /// active.
    Record(RecordArgs),
    /// Run a command through the proxy, answering every request from `_main.take` (or
    /// each test's take when a test-runner plugin is active)
    /// without contacting the network.
    Replay(ReplayArgs),
    /// Remove leftover `.partial` files (takes left behind by a crash, a refused
    /// recording or an unfinished end-of-run finalization) and temporary copies of them
    /// under the takes directory, listing each one. Only deletes local files; their server-side resources are
    /// first saved to `_resource.take` for `retake reap`.
    Clean(CleanArgs),
    /// Finish a recording run that crashed while `_session.take` had dependents: rename
    /// the `.partial` files it left (completing `_session.take.partial`) if every
    /// dependent test was re-recorded, as the run would have at its end; otherwise rename
    /// nothing and list the tests that must be included.
    Finalize(FinalizeArgs),
    /// Check the takes statically, without running tests or calling any API: every line
    /// parses and matches the take schema, the take is complete, the current
    /// `retake.toml`'s rules and redaction patterns accept it; also lists leftover
    /// `.partial` files, takes from failed or unfinished runs and stale takes. Exits 1 on
    /// errors (and on stale takes with `--fail-on-stale`).
    Check(CheckArgs),
    /// List every take: its test ID, age, the Retake version that recorded it, the models
    /// in its exchanges, its outcome or exit code, and why it is stale, if it is. Takes
    /// that cannot be read are listed with the reason and make it exit 1.
    Ls(LsArgs),
    /// Show takes readably: when and by which Retake each was recorded and how its run
    /// ended, then every exchange as a conversation (system prompt, new turns, the reply
    /// with its text, tool calls, and stop reason), streams assembled from their events
    /// and how they ended, blobs as references, resources and session IDs. Long parts are
    /// cut unless `--full`. Colour when stdout is a terminal, unless `NO_COLOR` is set.
    /// Exits 1 when a take cannot be read or found.
    Show(ShowArgs),
    /// Rewrite takes recorded in the previous take format to the current one, keeping
    /// their meaning. Every take this Retake reads is in format 1, the only format so
    /// far, so there is nothing to rewrite yet.
    Upgrade(UpgradeArgs),
    /// Delete the server-side resources (uploaded files, message batches) that
    /// recordings created and did not delete, as listed by `resource` records in the
    /// committed takes and in `_resource.take`, using your own ANTHROPIC_API_KEY (or
    /// ANTHROPIC_AUTH_TOKEN, as a bearer token) and OPENAI_API_KEY. Lists them and asks
    /// first; never deletes anything not named by such a record. Unlike `retake clean`,
    /// it acts on the provider account, not on local files.
    Reap(ReapArgs),
    /// Set up a project for Retake: add `*.take.partial` and `_resource.take` to
    /// `.gitignore` and mark the
    /// takes directory's `_blobs/` files as binary in `.gitattributes`, both in the current
    /// directory (creating them if needed). Running it again changes nothing.
    Init(InitArgs),
}

#[derive(Debug, Args)]
pub struct InitArgs {
    #[command(flatten)]
    pub takes: TakesDirArg,
}

#[derive(Debug, Args)]
pub struct ReapArgs {
    #[command(flatten)]
    pub takes: TakesDirArg,

    /// List the outstanding resources without deleting anything.
    #[arg(long, short = 'n')]
    pub dry_run: bool,

    /// Delete without asking (required when not on a TTY). `RETAKE_ASSUME_YES` accepts
    /// `1`/`true`/`yes`/`on`.
    #[arg(
        long,
        short = 'y',
        env = "RETAKE_ASSUME_YES",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub yes: bool,

    /// Where to send Anthropic deletions, as for `retake record`: this flag, else your
    /// ANTHROPIC_BASE_URL, else https://api.anthropic.com.
    #[arg(long, env = "RETAKE_RECORD_ANTHROPIC_URL", value_name = "URL")]
    pub record_anthropic_url: Option<String>,

    /// Where to send OpenAI deletions, as for `retake record`: this flag, else your
    /// OPENAI_BASE_URL, else https://api.openai.com/v1.
    #[arg(long, env = "RETAKE_RECORD_OPENAI_URL", value_name = "URL")]
    pub record_openai_url: Option<String>,
}

impl ReapArgs {
    /// The `--record-*-url` flag for `provider`, if given.
    pub fn record_url(&self, provider: Provider) -> Option<&str> {
        match provider {
            Provider::Anthropic => self.record_anthropic_url.as_deref(),
            Provider::OpenAi => self.record_openai_url.as_deref(),
        }
    }
}

#[derive(Debug, Args)]
pub struct CleanArgs {
    #[command(flatten)]
    pub takes: TakesDirArg,

    /// List the files that would be removed without removing them.
    #[arg(long, short = 'n')]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct CheckArgs {
    #[command(flatten)]
    pub takes: TakesDirArg,

    /// Configuration file whose redaction patterns and matching rules the takes are
    /// checked against. Default: `retake.toml` in the current directory, if there is one.
    #[arg(long, env = "RETAKE_CONFIG", value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Print the findings as JSON (`"version": 1`, see schema/check-v1.schema.json).
    #[arg(long)]
    pub json: bool,

    /// Exit 1 when a take is stale (recorded by an older Retake minor version before
    /// 1.0, major from 1.0). Stale takes are only a warning by default.
    #[arg(
        long,
        env = "RETAKE_FAIL_ON_STALE",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub fail_on_stale: bool,
}

#[derive(Debug, Args)]
pub struct LsArgs {
    #[command(flatten)]
    pub takes: TakesDirArg,

    /// Print the list as JSON (`"version": 1`, see schema/ls-v1.schema.json).
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    #[command(flatten)]
    pub takes: TakesDirArg,

    /// Takes to show, each a take file's path, a path relative to the takes directory
    /// (`.take` optional), or a test ID as `retake ls` prints it. Default: every take in
    /// the takes directory.
    #[arg(value_name = "TAKE|TEST-ID")]
    pub takes_or_ids: Vec<String>,

    /// Cut nothing: the whole system prompt, the earlier messages of each request,
    /// thinking, and long text and JSON in full.
    #[arg(long)]
    pub full: bool,

    /// Show only the exchange with this number (as in the take file, from 0).
    #[arg(long, value_name = "N")]
    pub exchange: Option<usize>,
}

#[derive(Debug, Args)]
pub struct UpgradeArgs {
    #[command(flatten)]
    pub takes: TakesDirArg,
}

#[derive(Debug, Args)]
pub struct FinalizeArgs {
    #[command(flatten)]
    pub takes: TakesDirArg,

    /// Configuration file, for the redaction patterns of the final secret scan. Default:
    /// `retake.toml` in the current directory, if there is one.
    #[arg(long, env = "RETAKE_CONFIG", value_name = "FILE")]
    pub config: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct TakesDirArg {
    /// Directory holding take files.
    #[arg(
        long,
        env = "RETAKE_TAKES_DIR",
        default_value = "tests/takes",
        value_name = "DIR"
    )]
    pub takes_dir: PathBuf,
}

#[derive(Debug, Args)]
pub struct RecordArgs {
    #[command(flatten)]
    pub common: CommonArgs,

    /// Replace an existing `_main.take` without asking (required when not on a TTY).
    /// `RETAKE_ASSUME_YES` accepts `1`/`true`/`yes`/`on`; `0`/`false`/`no`/`off` or empty
    /// mean no.
    #[arg(
        long,
        short = 'y',
        env = "RETAKE_ASSUME_YES",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub yes: bool,

    #[arg(
        long,
        env = "RETAKE_RECORD_ANTHROPIC_URL",
        value_name = "URL",
        help = "Where `retake record` sends Anthropic requests. Defaults to your \
                ANTHROPIC_BASE_URL, else https://api.anthropic.com. Not used by `retake replay`."
    )]
    pub record_anthropic_url: Option<String>,

    #[arg(
        long,
        env = "RETAKE_RECORD_OPENAI_URL",
        value_name = "URL",
        help = "Where `retake record` sends OpenAI requests, as an SDK's base URL, ending in \
                /v1. Defaults to your OPENAI_BASE_URL, else https://api.openai.com/v1. Not \
                used by `retake replay`."
    )]
    pub record_openai_url: Option<String>,

    /// Keep every error response as recorded. By default account errors (401, 402, 403,
    /// the Anthropic error types `authentication_error`, `permission_error` and
    /// `billing_error`, and OpenAI's `insufficient_quota`, `invalid_api_key` and spend
    /// and usage limits, in a stream or in an error body) refuse the recording, and
    /// transient errors (429, any 5xx, streams the provider cut off, and other error
    /// types except request errors) are dropped when retried successfully and otherwise
    /// refuse it. Of a status and an error type, the stricter decides.
    #[arg(
        long,
        env = "RETAKE_ALLOW_ERRORS",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub allow_errors: bool,

    /// Keep the takes of failed tests, marked `outcome: failed`, instead of discarding
    /// them and keeping the previous take (test-runner plugins only).
    #[arg(
        long,
        env = "RETAKE_KEEP_FAILED",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub keep_failed: bool,

    /// Store content Retake cannot scan as-is when its media type is in this
    /// comma-separated list (e.g. `image/*,application/pdf`), instead of withholding it.
    /// The take's footer lists every part stored this way.
    #[arg(
        long,
        env = "RETAKE_ALLOW_UNSCANNED",
        value_name = "MEDIA_TYPES",
        value_delimiter = ','
    )]
    pub allow_unscanned: Vec<String>,
}

impl RecordArgs {
    /// The `--record-*-url` flag for `provider`, if given.
    pub fn record_url(&self, provider: Provider) -> Option<&str> {
        match provider {
            Provider::Anthropic => self.record_anthropic_url.as_deref(),
            Provider::OpenAi => self.record_openai_url.as_deref(),
        }
    }
}

#[derive(Debug, Args)]
pub struct ReplayArgs {
    #[command(flatten)]
    pub common: CommonArgs,

    /// How fast recorded streams are served: `instant` (every event at once),
    /// `realtime` (at the recorded offsets), or a speed-up factor such as `4`
    /// (four times faster than recorded) or `0.5` (half as fast), at least `0.001`.
    #[arg(
        long,
        env = "RETAKE_PACING",
        default_value = "instant",
        value_name = "PACING"
    )]
    pub pacing: Pacing,

    /// Replay takes recorded from failed tests (kept with `--keep-failed`) instead of
    /// refusing them.
    #[arg(
        long,
        env = "RETAKE_ALLOW_FAILED",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub allow_failed: bool,

    /// Fail the run (exit 1) when a replayed take is stale: recorded by an older Retake
    /// minor version (major from 1.0), or with a different API version header than the
    /// client sends now. Stale takes are only a warning by default.
    #[arg(
        long,
        env = "RETAKE_FAIL_ON_STALE",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub fail_on_stale: bool,

    /// Print every difference between a recorded and a sent request that normalization
    /// rules hid, as each request is matched.
    #[arg(
        long,
        short = 'v',
        env = "RETAKE_VERBOSE",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub verbose: bool,
}

#[derive(Debug, Args)]
pub struct CommonArgs {
    /// Directory holding take files.
    #[arg(
        long,
        env = "RETAKE_TAKES_DIR",
        default_value = "tests/takes",
        value_name = "DIR"
    )]
    pub takes_dir: PathBuf,

    /// Configuration file. Default: `retake.toml` in the current directory, if there is
    /// one.
    #[arg(long, env = "RETAKE_CONFIG", value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// How long the end of a test waits for that test's requests still in flight before
    /// dropping them (test-runner plugins only), at most a day.
    #[arg(
        long,
        env = "RETAKE_INFLIGHT_TIMEOUT",
        default_value = "120",
        value_name = "SECONDS",
        value_parser = clap::value_parser!(u64).range(..=MAX_INFLIGHT_TIMEOUT_SECS)
    )]
    pub inflight_timeout: u64,

    /// Fail the run when a request arrives for a test that has already ended (late
    /// requests are always rejected and listed).
    #[arg(
        long,
        env = "RETAKE_FAIL_ON_LATE_REQUESTS",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub fail_on_late_requests: bool,

    /// The command to run, after `--`.
    #[arg(last = true, required = true, num_args = 1.., value_name = "COMMAND")]
    pub command: Vec<OsString>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::path::Path;

    #[test]
    fn cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_command_after_double_dash() {
        let cli =
            Cli::try_parse_from(["retake", "record", "--yes", "--", "pytest", "-k", "x"]).unwrap();
        let Command::Record(args) = cli.command else {
            panic!("expected record")
        };
        assert!(args.yes);
        assert_eq!(args.common.command, ["pytest", "-k", "x"]);
    }

    #[test]
    fn record_and_reap_read_assume_yes_from_env() {
        let mut cli = Cli::command();
        cli.build();
        for name in ["record", "reap"] {
            let yes = cli
                .find_subcommand(name)
                .unwrap()
                .get_arguments()
                .find(|arg| arg.get_id() == "yes")
                .unwrap();
            assert_eq!(
                yes.get_env(),
                Some(std::ffi::OsStr::new("RETAKE_ASSUME_YES")),
                "{name}"
            );
        }
    }

    #[test]
    fn parses_pacing() {
        let pacing = |args: &[&str]| {
            let cli = Cli::try_parse_from(
                ["retake", "replay"]
                    .iter()
                    .chain(args)
                    .chain(&["--", "true"]),
            )?;
            let Command::Replay(args) = cli.command else {
                panic!("expected replay")
            };
            Ok::<_, clap::Error>(args.pacing)
        };
        assert_eq!(pacing(&[]).unwrap(), Pacing::Instant);
        assert_eq!(pacing(&["--pacing", "realtime"]).unwrap(), Pacing::Realtime);
        assert_eq!(pacing(&["--pacing", "4x"]).unwrap(), Pacing::Speedup(4.0));
        assert!(pacing(&["--pacing", "0"]).is_err());
        let tiny = pacing(&["--pacing", "1e-28"]).unwrap_err().to_string();
        assert!(
            tiny.contains("a speed-up factor of at least 0.001"),
            "{tiny}"
        );
        assert!(Cli::try_parse_from(["retake", "record", "--pacing", "4", "--", "true"]).is_err());
    }

    #[test]
    fn inflight_timeout_is_at_most_a_day() {
        let timeout = |value: &str| {
            let cli = Cli::try_parse_from([
                "retake",
                "replay",
                "--inflight-timeout",
                value,
                "--",
                "true",
            ])?;
            let Command::Replay(args) = cli.command else {
                panic!("expected replay")
            };
            Ok::<_, clap::Error>(args.common.inflight_timeout)
        };
        assert_eq!(timeout("0").unwrap(), 0);
        assert_eq!(timeout("86400").unwrap(), 86_400);
        assert!(timeout("86401").is_err());
        assert!(timeout("18446744073709552").is_err());
    }

    #[test]
    fn parses_allow_unscanned_and_config() {
        let cli = Cli::try_parse_from([
            "retake",
            "record",
            "--allow-unscanned",
            "image/*,application/pdf",
            "--config",
            "x.toml",
            "--",
            "true",
        ])
        .unwrap();
        let Command::Record(args) = cli.command else {
            panic!("expected record")
        };
        assert_eq!(args.allow_unscanned, ["image/*", "application/pdf"]);
        assert_eq!(args.common.config.as_deref(), Some(Path::new("x.toml")));
        assert!(
            Cli::try_parse_from(["retake", "replay", "--allow-unscanned", "x/y", "--", "t"])
                .is_err()
        );
    }

    #[test]
    fn parses_clean_and_init() {
        let cli =
            Cli::try_parse_from(["retake", "clean", "--dry-run", "--takes-dir", "t"]).unwrap();
        let Command::Clean(args) = cli.command else {
            panic!("expected clean")
        };
        assert!(args.dry_run);
        assert_eq!(args.takes.takes_dir, Path::new("t"));
        let Command::Init(args) = Cli::try_parse_from(["retake", "init"]).unwrap().command else {
            panic!("expected init")
        };
        assert_eq!(args.takes.takes_dir, Path::new("tests/takes"));
    }

    #[test]
    fn parses_check_ls_and_upgrade() {
        let cli = Cli::try_parse_from([
            "retake",
            "check",
            "--json",
            "--fail-on-stale",
            "--takes-dir",
            "t",
        ])
        .unwrap();
        let Command::Check(args) = cli.command else {
            panic!("expected check")
        };
        assert!(args.json && args.fail_on_stale);
        assert_eq!(args.takes.takes_dir, Path::new("t"));
        let Command::Ls(args) = Cli::try_parse_from(["retake", "ls"]).unwrap().command else {
            panic!("expected ls")
        };
        assert!(!args.json);
        assert_eq!(args.takes.takes_dir, Path::new("tests/takes"));
        assert!(matches!(
            Cli::try_parse_from(["retake", "upgrade"]).unwrap().command,
            Command::Upgrade(_)
        ));
        assert!(Cli::try_parse_from(["retake", "ls", "--fail-on-stale"]).is_err());
    }

    #[test]
    fn parses_show() {
        let cli = Cli::try_parse_from(["retake", "show", "a.take", "t::x", "--full"]).unwrap();
        let Command::Show(args) = cli.command else {
            panic!("expected show")
        };
        assert_eq!(args.takes_or_ids, ["a.take", "t::x"]);
        assert!(args.full);
        assert_eq!(args.exchange, None);
        let cli = Cli::try_parse_from(["retake", "show", "--exchange", "2"]).unwrap();
        let Command::Show(args) = cli.command else {
            panic!("expected show")
        };
        assert!(args.takes_or_ids.is_empty() && !args.full);
        assert_eq!(args.exchange, Some(2));
        assert!(Cli::try_parse_from(["retake", "show", "--exchange", "-1"]).is_err());
    }

    #[test]
    fn parses_reap() {
        let cli = Cli::try_parse_from(["retake", "reap", "--dry-run", "--yes"]).unwrap();
        let Command::Reap(args) = cli.command else {
            panic!("expected reap")
        };
        assert!(args.dry_run && args.yes);
        assert_eq!(args.takes.takes_dir, Path::new("tests/takes"));
        assert!(Cli::try_parse_from(["retake", "reap", "--", "x"]).is_err());
    }

    #[test]
    fn requires_a_command() {
        assert!(Cli::try_parse_from(["retake", "replay"]).is_err());
        assert!(Cli::try_parse_from(["retake", "replay", "--"]).is_err());
    }
}
