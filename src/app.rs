//! A whole `retake record` / `retake replay` run.

use crate::child;
use crate::cli::{Cli, Command, CommonArgs, RecordArgs, ReplayArgs};
use crate::config::Config;
use crate::control::{Kind, RunReport, Sink, Takes, new_token};
use crate::errors::{ErrorTracker, Verdict};
use crate::exchange::Provider;
use crate::guard::{self, Decision};
use crate::matcher::{MatcherCtor, MatcherReport, content::ContentMatcher};
use crate::proxy::{Counters, Mode, Proxy, ProxyState, SharedMatcher, Upstreams};
use crate::redact::body::MediaRange;
use crate::redact::policy::Policy;
use crate::take::{TakeFooter, TakeHeader, TakeStore, jsonl::JsonlTakeStore};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// File name of the take used when no test-runner plugin is active (ADR 0002 item 6).
pub const MAIN_TAKE: &str = "_main.take";

/// Exit code for Retake's own failures before or around the command (bad setup,
/// refusal to replace a take, unreadable take).
pub const SETUP_FAILURE: i32 = 2;

/// Value given to `ANTHROPIC_API_KEY` during replay when it is unset, so SDKs that refuse
/// to start without a key still run. Replay never sends it anywhere.
pub const REPLAY_PLACEHOLDER_KEY: &str = "retake-replay-placeholder-key";

/// Where `retake record` sends Anthropic requests when nothing else is configured.
pub const DEFAULT_ANTHROPIC_URL: &str = "https://api.anthropic.com";

/// The pluggable parts of a run: take storage and matching.
pub struct Backends {
    pub store: Arc<dyn TakeStore>,
    pub matcher: MatcherCtor,
}

impl Backends {
    /// What the `retake` binary uses, redacting and matching with `policy`; blobs live
    /// in `takes_dir`'s `_blobs/` (ADR 0009 item 4).
    pub fn production(policy: Arc<Policy>, takes_dir: &Path) -> Backends {
        Backends {
            store: Arc::new(JsonlTakeStore::new(Arc::clone(&policy)).with_takes_dir(takes_dir)),
            matcher: ContentMatcher::ctor(policy),
        }
    }
}

/// What a run is set up with before anything starts.
struct Setup {
    backends: Backends,
    policy: Arc<Policy>,
    token: String,
}

/// Loads `retake.toml`, makes the run's token and policy (ADR 0005, ADR 0006 item 3), and
/// builds the backends with them.
fn setup(
    common: &CommonArgs,
    allow_unscanned: &[String],
    backends: fn(Arc<Policy>, &Path) -> Backends,
) -> anyhow::Result<Setup> {
    let config = Config::load(common.config.as_deref())?;
    let allow = allow_unscanned
        .iter()
        .map(|r| MediaRange::parse(r))
        .collect::<anyhow::Result<Vec<_>>>()
        .map_err(|e| e.context("--allow-unscanned"))?;
    let token = new_token();
    let policy = Arc::new(Policy::new(&config, Some(&token), allow));
    Ok(Setup {
        backends: backends(Arc::clone(&policy), &common.takes_dir),
        policy,
        token,
    })
}

/// Runs the CLI and returns the process exit code: the wrapped command's, or
/// [`SETUP_FAILURE`], or 1 when the command succeeded but Retake's part of the run failed.
/// `backends` builds the take store and matcher from the run's policy.
pub async fn run(cli: Cli, backends: fn(Arc<Policy>, &Path) -> Backends) -> i32 {
    let result = match cli.command {
        Command::Record(args) => match setup(&args.common, &args.allow_unscanned, backends) {
            Ok(s) => record(args, s).await,
            Err(e) => Err(e),
        },
        Command::Replay(args) => match setup(&args.common, &[], backends) {
            Ok(s) => replay(args, s).await,
            Err(e) => Err(e),
        },
        Command::Clean(args) => {
            crate::leftovers::clean(&args.takes.takes_dir, args.dry_run, &mut std::io::stderr())
                .map(|_| 0)
        }
        Command::Finalize(args) => finalize(&args, backends),
        Command::Check(args) => check(&args),
        Command::Ls(args) => ls(&args),
        Command::Show(args) => show(&args),
        Command::Upgrade(args) => crate::upgrade::run(&args.takes.takes_dir).map(|outcome| {
            for line in &outcome.lines {
                eprintln!("retake: {line}");
            }
            i32::from(outcome.failed)
        }),
        Command::Init(args) => init(&args.takes.takes_dir),
        Command::Reap(args) => reap(&args).await,
    };
    result.unwrap_or_else(|e| {
        eprintln!("retake: {e:#}");
        SETUP_FAILURE
    })
}

/// `retake finalize` (ADR 0007 item 12).
fn finalize(
    args: &crate::cli::FinalizeArgs,
    backends: fn(Arc<Policy>, &Path) -> Backends,
) -> anyhow::Result<i32> {
    let config = Config::load(args.config.as_deref())?;
    let policy = Arc::new(Policy::new(&config, None, Vec::new()));
    let store = backends(policy, &args.takes.takes_dir).store;
    let outcome = crate::finalize::from_disk(store.as_ref(), &args.takes.takes_dir)?;
    for line in &outcome.lines {
        eprintln!("retake: {line}");
    }
    Ok(i32::from(outcome.failed))
}

/// `retake check` (ADR 0010 item 6).
fn check(args: &crate::cli::CheckArgs) -> anyhow::Result<i32> {
    let started = std::time::Instant::now();
    let config = Config::load(args.config.as_deref())?;
    let policy = Arc::new(Policy::new(&config, None, Vec::new()));
    let report = crate::check::run(&args.takes.takes_dir, &policy, args.fail_on_stale)?;
    if args.json {
        crate::schema::debug_check(crate::schema::check_v1(), "retake check --json", &report)?;
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", crate::check::render(&report, started.elapsed()));
    }
    Ok(report.exit_code())
}

/// `retake ls` (ADR 0010 item 7).
fn ls(args: &crate::cli::LsArgs) -> anyhow::Result<i32> {
    let listing = crate::ls::list(&args.takes.takes_dir, SystemTime::now())?;
    if args.json {
        crate::schema::debug_check(crate::schema::ls_v1(), "retake ls --json", &listing)?;
        println!("{}", serde_json::to_string_pretty(&listing)?);
    } else {
        print!("{}", crate::ls::render(&listing));
    }
    // ADR 0010 item 7: everything readable is listed, then unreadable takes fail the run.
    let unreadable = listing.takes.iter().filter(|t| t.error.is_some()).count();
    if unreadable > 0 {
        eprintln!("retake: {unreadable} take(s) could not be read; `retake check` says more");
    }
    Ok(i32::from(unreadable > 0))
}

/// `retake show`: every take named, in order; one that cannot be read or found is
/// reported and makes it exit 1, after the others are shown.
fn show(args: &crate::cli::ShowArgs) -> anyhow::Result<i32> {
    use std::io::Write;
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let options = crate::show::terminal::Options {
        full: args.full,
        exchange: args.exchange,
        color: std::io::stdout().is_terminal() && !no_color,
    };
    let targets = crate::show::resolve(&args.takes.takes_dir, &args.takes_or_ids)?;
    if targets.is_empty() {
        eprintln!("retake: no takes in {}", args.takes.takes_dir.display());
    }
    let mut stdout = std::io::stdout().lock();
    let mut failed = 0;
    let mut first = true;
    for target in targets {
        let shown = target.and_then(|t| {
            let view = crate::show::load(&t, SystemTime::now())
                .map_err(|e| format!("cannot read {}: {e:#}", t.path.display()))?;
            match args.exchange {
                Some(n) if !view.exchanges.iter().any(|e| e.index == n) => Err(format!(
                    "{} has no exchange {n} ({})",
                    t.label,
                    crate::show::exchange_numbers(&view)
                )),
                _ => Ok(crate::show::terminal::render(&view, &options)),
            }
        });
        match shown {
            Ok(text) => {
                if !first {
                    writeln!(stdout)?;
                }
                first = false;
                stdout.write_all(text.as_bytes())?;
            }
            Err(e) => {
                stdout.flush()?;
                eprintln!("retake: {e}");
                failed += 1;
            }
        }
    }
    Ok(i32::from(failed > 0))
}

/// `retake reap` (ADR 0003 item 9): the destination and credentials of `retake record`.
async fn reap(args: &crate::cli::ReapArgs) -> anyhow::Result<i32> {
    let inherited = std::env::var("ANTHROPIC_BASE_URL").ok();
    let destination =
        record_destination(args.record_anthropic_url.as_deref(), inherited.as_deref());
    let client = crate::reap::Client::new(
        destination,
        crate::reap::Credential::from_env(
            std::env::var("ANTHROPIC_API_KEY").ok(),
            std::env::var("ANTHROPIC_AUTH_TOKEN").ok(),
        ),
    )?;
    let options = crate::reap::Options {
        dry_run: args.dry_run,
        assume_yes: args.yes,
        interactive: interactive(),
    };
    crate::reap::run(
        &args.takes.takes_dir,
        &client,
        &options,
        &mut std::io::stdin().lock(),
        &mut std::io::stderr(),
    )
    .await
}

/// `retake init` (ADR 0003 item 5).
fn init(takes_dir: &Path) -> anyhow::Result<i32> {
    let path = Path::new(".gitignore");
    let line = crate::leftovers::GITIGNORE_LINE;
    if crate::leftovers::init(path)? {
        eprintln!("retake: added {line} to {}", path.display());
    } else {
        eprintln!("retake: {} already ignores {line}", path.display());
    }
    let line = crate::leftovers::RESOURCE_GITIGNORE_LINE;
    if crate::leftovers::init_resource_take(path)? {
        eprintln!("retake: added {line} to {}", path.display());
    } else {
        eprintln!("retake: {} already ignores {line}", path.display());
    }
    let path = Path::new(".gitattributes");
    let cwd = std::env::current_dir()
        .map_err(|e| anyhow::anyhow!("cannot read the current directory: {e}"))?;
    let line = crate::leftovers::gitattributes_line(takes_dir, &cwd)?;
    if crate::leftovers::init_gitattributes(path, &line)? {
        eprintln!("retake: added {line} to {}", path.display());
    } else {
        eprintln!("retake: {} already has {line}", path.display());
    }
    Ok(0)
}

fn take_path(common: &CommonArgs) -> PathBuf {
    common.takes_dir.join(MAIN_TAKE)
}

/// The record destination: the `--record-anthropic-url` flag (or its env var), else the
/// `ANTHROPIC_BASE_URL` retake itself was started with, else [`DEFAULT_ANTHROPIC_URL`].
/// Read before the wrapped command gets its own `ANTHROPIC_BASE_URL`.
pub fn record_destination(flag: Option<&str>, inherited_base_url: Option<&str>) -> String {
    [flag, inherited_base_url]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|url| !url.is_empty())
        .unwrap_or(DEFAULT_ANTHROPIC_URL)
        .trim_end_matches('/')
        .to_owned()
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

async fn record(args: RecordArgs, setup: Setup) -> anyhow::Result<i32> {
    let backends = &setup.backends;
    let path = take_path(&args.common);
    let inherited = std::env::var("ANTHROPIC_BASE_URL").ok();
    let destination =
        record_destination(args.record_anthropic_url.as_deref(), inherited.as_deref());
    confirm_replace(&path, args.yes, interactive())?;
    // ADR 0007 item 12: test takes using IDs from `_session.take`.
    let found = crate::dependents::find(backends.store.as_ref(), &args.common.takes_dir)?;
    for warning in &found.warnings {
        eprintln!("retake: warning: {warning}");
    }
    confirm_dependents(
        &found.dependents,
        args.yes,
        interactive(),
        &mut std::io::stdin().lock(),
        &mut std::io::stderr(),
    )?;

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let header = TakeHeader::new(SystemTime::now(), None);
    let writer = backends.store.create(&path, &header)?;
    let writer = Arc::new(Mutex::new(Some(writer)));
    // ADR 0003 item 4, unless --allow-errors keeps everything as recorded.
    let errors = (!args.allow_errors).then(|| Arc::new(Mutex::new(ErrorTracker::new())));

    // Never follow a redirect (review finding M1): the client gets the 3xx as the
    // provider sent it, and the take records it. Following it would send `x-api-key`,
    // which reqwest does not strip, and the body to another origin, and record the
    // final response as if the configured upstream had answered.
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| anyhow::anyhow!("cannot build HTTP client: {e}"))?;
    let takes = Arc::new(
        Takes::new(
            Kind::Record {
                store: Arc::clone(&backends.store),
                allow_errors: args.allow_errors,
                keep_failed: args.keep_failed,
            },
            args.common.takes_dir.clone(),
            Sink::Record {
                writer: Arc::clone(&writer),
                errors: errors.clone(),
            },
            Duration::from_secs(args.common.inflight_timeout),
            setup.token.clone(),
        )
        .finalize_at_end(found.dependents),
    );
    let state = Arc::new(ProxyState::new(
        Mode::Record {
            client,
            upstreams: Upstreams {
                anthropic: destination.clone(),
            },
        },
        Arc::clone(&takes),
        Arc::clone(&setup.policy),
    ));

    // The destination as printed: it may hold a key in its userinfo.
    let shown = setup.policy.printable(&destination);
    eprintln!("retake: Recording Anthropic traffic via {shown}");
    let code = match run_command(&state, &args.common.command, &[]).await? {
        child::Exit::Exited(code) => code,
        // The command never ran, so it made no requests: there is nothing to record,
        // and the previous takes must stay as they are. Only the `.partial` goes.
        child::Exit::NotStarted(code) => {
            let discarded = match writer.lock().ok().and_then(|mut w| w.take()) {
                Some(w) => tokio::task::spawn_blocking(move || w.discard())
                    .await
                    .map_err(|e| anyhow::anyhow!("take writer panicked: {e}"))
                    .and_then(|r| r),
                None => Ok(()),
            };
            let kept = if path.exists() {
                format!("{} was left unchanged", path.display())
            } else {
                "no take was written".to_owned()
            };
            eprintln!("retake: nothing recorded: the command could not be started; {kept}");
            if let Err(e) = discarded {
                eprintln!("retake: could not remove {}.partial: {e:#}", path.display());
            }
            return Ok(code);
        }
    };
    let run = finish_run(&takes, code, args.common.fail_on_late_requests).await;
    let plugin = takes.plugin_active();

    let verdict = match &errors {
        Some(e) => match e.lock() {
            Ok(tracker) => tracker.verdict(),
            Err(_) => Verdict {
                dropped: Vec::new(),
                refusals: vec!["the error tracker is unusable after an earlier panic".into()],
            },
        },
        None => Verdict::default(),
    };
    // ADR 0003 items 2–3: a recording with a failed write is incomplete; it is refused
    // like one with account errors.
    let write_failed = writer
        .lock()
        .ok()
        .and_then(|w| w.as_ref().and_then(|w| w.write_error()));
    let refused = !verdict.refusals.is_empty() || write_failed.is_some();
    // With a plugin active, an unused `_main.take` is not replaced.
    let main_unused = plugin
        && writer
            .lock()
            .ok()
            .is_some_and(|w| w.as_ref().is_some_and(|w| w.exchanges() == 0));
    // ADR 0003 item 4 (decision D4): a refused recording keeps its `.partial` for
    // debugging, unless the final secret scan finds a secret in it.
    let mut leftover = None;
    let finished = match writer.lock().ok().and_then(|mut w| w.take()) {
        Some(w) if refused => {
            let mut reasons = verdict.refusals.clone();
            reasons.extend(write_failed.iter().map(|e| format!("a write failed: {e}")));
            let reason = reasons.join("; ");
            tokio::task::spawn_blocking(move || w.keep(&reason))
                .await
                .map_err(|e| anyhow::anyhow!("take writer panicked: {e}"))
                .and_then(|r| r)
                .map(|l| leftover = Some(l))
        }
        Some(w) if main_unused => tokio::task::spawn_blocking(move || w.discard())
            .await
            .map_err(|e| anyhow::anyhow!("take writer panicked: {e}"))
            .and_then(|r| r),
        Some(w) => tokio::task::spawn_blocking(move || w.finish(&TakeFooter::run_exit(code)))
            .await
            .map_err(|e| anyhow::anyhow!("take writer panicked: {e}"))
            .and_then(|r| r),
        None => Err(anyhow::anyhow!(
            "take writer is unusable after an earlier panic"
        )),
    };

    let c = &state.counters;
    let write_errors = Counters::get(&c.write_errors);
    let target = if main_unused {
        format!("per-test takes in {}", args.common.takes_dir.display())
    } else {
        path.display().to_string()
    };
    let mut summary = format!(
        "retake: recorded {} exchange(s) to {target} (Anthropic traffic via {shown})",
        Counters::get(&c.recorded),
    );
    for (n, what) in [
        (
            Counters::get(&c.interrupted_streams),
            "stream(s) recorded as interrupted",
        ),
        (Counters::get(&c.not_recorded), "not recorded (unsupported)"),
        (Counters::get(&c.upstream_errors), "upstream error(s)"),
        (write_errors, "write error(s)"),
    ] {
        if n > 0 {
            summary.push_str(&format!(", {n} {what}"));
        }
    }
    eprintln!("{summary}");
    if !verdict.dropped.is_empty() {
        eprintln!(
            "retake: dropped {} exchange(s) that a successful retry superseded:",
            verdict.dropped.len()
        );
        for line in &verdict.dropped {
            eprintln!("retake:   {line}");
        }
    }

    for line in &run.lines {
        eprintln!("retake: {line}");
    }
    // ADR 0003 item 9: listed, never a reason to refuse the recording.
    let resources = state
        .resources
        .lock()
        .map(|r| r.clone())
        .unwrap_or_default();
    for line in crate::resource::summary(&resources) {
        eprintln!("retake: {line}");
    }
    let mut failed = write_errors > 0 || refused || run.failed;
    if refused {
        let kept = match &leftover {
            Some(l) => format!("; {}", l.describe()),
            None => String::new(),
        };
        eprintln!(
            "retake: recording refused; {} was left unchanged{kept}:",
            path.display()
        );
        for reason in &verdict.refusals {
            eprintln!("retake:   {reason}");
        }
        if let Some(e) = &write_failed {
            eprintln!("retake:   a write failed: {e}");
        }
        if !verdict.refusals.is_empty() {
            eprintln!("retake: pass --allow-errors to keep the recording despite these errors");
        }
    }
    if let Err(e) = finished {
        let action = if refused { "keep" } else { "finish" };
        eprintln!("retake: could not {action} {}: {e:#}", path.display());
        failed = true;
    }
    Ok(fail_if(code, failed))
}

async fn replay(args: ReplayArgs, setup: Setup) -> anyhow::Result<i32> {
    let backends = &setup.backends;
    let path = take_path(&args.common);
    // A run with a test-runner plugin may have no `_main.take`; its absence is then
    // reported after the command. With no take at all in the directory, nothing can be
    // replayed: fail before running the command, as without a plugin.
    let mut stale: Vec<(PathBuf, String)> = Vec::new();
    let main = if path.exists() || !has_any_take(&args.common.takes_dir) {
        let (matcher, by_version) = load_main(&path, backends)?;
        stale.extend(by_version.map(|reason| (path.clone(), reason)));
        Some(matcher)
    } else {
        None
    };
    let missing = format!(
        "{} does not exist; record it with `retake record`",
        path.display()
    );
    let takes = Arc::new(Takes::new(
        Kind::Replay {
            store: Arc::clone(&backends.store),
            matcher: Arc::clone(&backends.matcher),
            allow_failed: args.allow_failed,
        },
        args.common.takes_dir.clone(),
        Sink::Replay {
            matcher: main.clone(),
            missing: missing.clone(),
        },
        Duration::from_secs(args.common.inflight_timeout),
        setup.token.clone(),
    ));
    let state = Arc::new(ProxyState::new(
        Mode::Replay {
            pacing: args.pacing,
            verbose: args.verbose,
        },
        Arc::clone(&takes),
        Arc::clone(&setup.policy),
    ));

    let mut env = Vec::new();
    if std::env::var_os("ANTHROPIC_API_KEY").is_none() {
        env.push(("ANTHROPIC_API_KEY", REPLAY_PLACEHOLDER_KEY.to_owned()));
    }
    let code = match run_command(&state, &args.common.command, &env).await? {
        child::Exit::Exited(code) => code,
        child::Exit::NotStarted(code) => {
            eprintln!("retake: nothing replayed: the command could not be started");
            return Ok(code);
        }
    };
    let run = finish_run(&takes, code, args.common.fail_on_late_requests).await;
    let plugin = takes.plugin_active();

    let report = match (&main, plugin) {
        // With a plugin, `_main.take` only serves requests made before `hello`.
        (_, true) => MatcherReport::default(),
        (Some(m), false) => match m.lock() {
            Ok(mut m) => m.finish(),
            Err(_) => MatcherReport {
                lines: vec!["matcher is unusable after an earlier panic".to_owned()],
                failed: true,
                ..MatcherReport::default()
            },
        },
        (None, false) => MatcherReport {
            lines: vec![missing],
            failed: true,
            ..MatcherReport::default()
        },
    };

    let c = &state.counters;
    let (unmatched, exhausted) = (Counters::get(&c.unmatched), Counters::get(&c.exhausted));
    let withheld = Counters::get(&c.withheld);
    let source = if plugin {
        format!("per-test takes in {}", args.common.takes_dir.display())
    } else {
        path.display().to_string()
    };
    let mut summary = format!(
        "retake: replayed {} exchange(s) from {source}",
        Counters::get(&c.replayed),
    );
    for (n, what) in [
        (unmatched, "unmatched"),
        (exhausted, "exhausted"),
        (withheld, "withheld"),
    ] {
        if n > 0 {
            summary.push_str(&format!(", {n} {what}"));
        }
    }
    eprintln!("{summary}");
    // ADR 0008 item 17: exact and rule-dependent matches, per rule, over every take.
    let mut stats = report.stats.clone();
    stats.add(&run.stats);
    if let Some(line) = stats.summary() {
        eprintln!("retake: {line}");
    }
    for line in report.lines.iter().chain(&run.lines) {
        eprintln!("retake: {line}");
    }
    // ADR 0007 items 7-8: a request without a recorded response fails the run.
    // ADR 0005 item 9: so does a recorded response whose body was withheld.
    let failed_requests = unmatched + exhausted + withheld;
    if failed_requests > 0 {
        eprintln!(
            "retake: replay failed: {failed_requests} request(s) had no recorded response \
             ({unmatched} unmatched, {exhausted} exhausted, {withheld} withheld)"
        );
    }
    // ADR 0010 items 4-5: stale takes warn, or fail with --fail-on-stale.
    if !plugin {
        stale.extend(report.stale.iter().map(|r| (path.clone(), r.clone())));
    }
    stale.extend(run.stale.iter().cloned());
    for (take, reason) in &stale {
        eprintln!("retake: {}", crate::staleness::warning(take, reason));
    }
    let stale_failed = args.fail_on_stale && !stale.is_empty();
    if stale_failed {
        eprintln!(
            "retake: replay failed: {} stale take(s) (--fail-on-stale)",
            stale.len()
        );
    }
    Ok(fail_if(
        code,
        report.failed || run.failed || failed_requests > 0 || stale_failed,
    ))
}

/// Whether `dir` holds any take file (`*.take`, at any depth). `.partial` files do not
/// count.
fn has_any_take(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => has_any_take(&path),
            Ok(_) => {
                path.extension().is_some_and(|e| e == "take")
                    && entry.file_name() != crate::resource::RESOURCE_TAKE
            }
            Err(_) => false,
        }
    })
}

/// Loads `_main.take` for replay, with its warnings, and why it is stale by version.
fn load_main(path: &Path, backends: &Backends) -> anyhow::Result<(SharedMatcher, Option<String>)> {
    let take = backends
        .store
        .load(path)
        .map_err(|e| e.context(format!("cannot load {}", path.display())))?;
    // ADR 0001 item 4: takes are renamed from `.partial` only after the footer is
    // written, so a missing footer means damage, a hand edit or another writer.
    let Some(footer) = &take.footer else {
        anyhow::bail!(
            "{} is incomplete (no footer record); re-record it or repair the file",
            path.display()
        );
    };
    if let Some(warning) = footer.run_warning(path) {
        eprintln!("retake: warning: {warning}");
    }
    if take.unfinished_streams > 0 {
        eprintln!(
            "retake: warning: {} holds {} streamed exchange(s) that never finished; \
             they are not replayed",
            path.display(),
            take.unfinished_streams
        );
    }
    let stale = crate::staleness::by_version(take.header.retake_version.as_deref());
    let matcher = (backends.matcher)(take)
        .map_err(|e| e.context(format!("cannot load {}", path.display())))?;
    Ok((Arc::new(Mutex::new(matcher)), stale))
}

/// Closes `_session.take` and collects the per-test summary (blocking I/O).
async fn finish_run(takes: &Arc<Takes>, code: i32, fail_on_late: bool) -> RunReport {
    let takes = Arc::clone(takes);
    tokio::task::spawn_blocking(move || takes.finish_run(code, fail_on_late))
        .await
        .unwrap_or_else(|e| RunReport {
            lines: vec![format!("finishing the run's takes panicked: {e}")],
            failed: true,
            ..RunReport::default()
        })
}

/// Starts the proxy, runs the command against it, stops the proxy.
async fn run_command(
    state: &Arc<ProxyState>,
    command: &[std::ffi::OsString],
    extra_env: &[(&str, String)],
) -> anyhow::Result<child::Exit> {
    let proxy = Proxy::start(Arc::clone(state)).await?;
    // ADR 0006 item 2: what a test-runner plugin needs to reach the control endpoints.
    let mut env = vec![
        ("ANTHROPIC_BASE_URL", proxy.base_url(Provider::Anthropic)),
        ("RETAKE_URL", format!("http://{}", proxy.addr())),
        ("RETAKE_TOKEN", state.takes.token.clone()),
    ];
    env.extend(extra_env.iter().cloned());
    let exit = child::run(command, &env).await;
    proxy.stop().await;
    exit
}

/// The command's exit code, or 1 if it succeeded but Retake's part failed.
fn fail_if(code: i32, retake_failed: bool) -> i32 {
    if code == 0 && retake_failed { 1 } else { code }
}

/// ADR 0007 item 12: when `_session.take` has dependents, warn, then ask on a TTY and
/// refuse headless unless pre-approved (as in ADR 0002 item 6).
fn confirm_dependents(
    dependents: &[crate::dependents::Dependent],
    assume_yes: bool,
    interactive: bool,
    input: &mut impl std::io::BufRead,
    out: &mut impl std::io::Write,
) -> anyhow::Result<()> {
    if dependents.is_empty() {
        return Ok(());
    }
    let session = crate::control::SESSION_TAKE;
    writeln!(
        out,
        "retake: {} test take(s) use IDs from {session}, which session fixtures replace \
         with new ones on every recording run:",
        dependents.len()
    )?;
    for line in crate::dependents::describe(dependents) {
        writeln!(out, "retake: {line}")?;
    }
    writeln!(
        out,
        "retake: takes are finalized at the end of this run, and only if all of these \
         tests are re-recorded in it; otherwise no take is finalized and the run fails"
    )?;
    match guard::decide(true, assume_yes, interactive) {
        Decision::Proceed => Ok(()),
        Decision::Refuse => anyhow::bail!(
            "refusing to re-record {session} while test takes depend on it in a \
             non-interactive run; pass --yes or set RETAKE_ASSUME_YES=1 to allow it"
        ),
        Decision::Ask => {
            let ok = guard::confirm("retake: continue? [y/N] ", input, out)?;
            anyhow::ensure!(ok, "not recording");
            Ok(())
        }
    }
}

/// ADR 0002 item 6: warn and ask on a TTY, refuse headless unless pre-approved.
fn confirm_replace(path: &Path, assume_yes: bool, interactive: bool) -> anyhow::Result<()> {
    let Some(existing) = guard::existing_take(path) else {
        return Ok(());
    };
    match guard::decide(true, assume_yes, interactive) {
        Decision::Proceed => Ok(()),
        Decision::Refuse => anyhow::bail!(
            "refusing to replace {} in a non-interactive run; pass --yes or set \
             RETAKE_ASSUME_YES=1 to allow it",
            existing.display()
        ),
        Decision::Ask => {
            let ok = guard::ask(
                &existing,
                &mut std::io::stdin().lock(),
                &mut std::io::stderr(),
            )?;
            anyhow::ensure!(ok, "not replacing {}", existing.display());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_takes_at_any_depth_but_not_partials() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!has_any_take(&dir.path().join("missing")));
        assert!(!has_any_take(dir.path()));
        let nested = dir.path().join("t.py/test_x");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("case-a.take.partial"), b"").unwrap();
        assert!(!has_any_take(dir.path()));
        std::fs::write(nested.join("case-a.take"), b"").unwrap();
        assert!(has_any_take(dir.path()));
    }

    #[test]
    fn retake_failure_only_overrides_success() {
        assert_eq!(fail_if(0, false), 0);
        assert_eq!(fail_if(0, true), 1);
        assert_eq!(fail_if(3, true), 3);
        assert_eq!(fail_if(3, false), 3);
    }

    #[test]
    fn record_destination_precedence() {
        assert_eq!(record_destination(None, None), DEFAULT_ANTHROPIC_URL);
        assert_eq!(record_destination(None, Some("")), DEFAULT_ANTHROPIC_URL);
        assert_eq!(
            record_destination(None, Some("https://gw.example.com/")),
            "https://gw.example.com"
        );
        assert_eq!(
            record_destination(Some("http://flag"), Some("https://gw.example.com")),
            "http://flag"
        );
    }

    #[test]
    fn dependents_need_confirmation() {
        let deps = [crate::dependents::Dependent {
            test_id: "t.py::test_a".into(),
            take: PathBuf::from("t.py/test_a.take"),
            ids: Default::default(),
        }];
        let confirm = |deps: &[_], yes, tty, answer: &str| {
            let mut out = Vec::new();
            let r = confirm_dependents(deps, yes, tty, &mut answer.as_bytes(), &mut out);
            (r, String::from_utf8(out).unwrap())
        };
        let (r, out) = confirm(&[], false, false, "");
        assert!(r.is_ok() && out.is_empty());
        let (r, out) = confirm(&deps, false, false, "");
        assert!(r.unwrap_err().to_string().contains("--yes"));
        assert!(out.contains("t.py::test_a (t.py/test_a.take)"), "{out}");
        assert!(confirm(&deps, true, false, "").0.is_ok());
        assert!(confirm(&deps, false, true, "y\n").0.is_ok());
        let (r, out) = confirm(&deps, false, true, "n\n");
        assert!(r.is_err());
        assert!(out.contains("continue? [y/N]"), "{out}");
    }

    #[test]
    fn headless_refuses_existing_take_without_yes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MAIN_TAKE);
        assert!(
            confirm_replace(&path, false, false).is_ok(),
            "nothing to replace"
        );
        std::fs::write(&path, b"{}\n").unwrap();
        let err = confirm_replace(&path, false, false).unwrap_err();
        assert!(err.to_string().contains("--yes"));
        assert!(confirm_replace(&path, true, false).is_ok());
    }
}
