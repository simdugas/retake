//! A whole `retake record` / `retake replay` run.

use crate::child;
use crate::cli::{Cli, Command, CommonArgs, RecordArgs, ReplayArgs};
use crate::config::Config;
use crate::control::{Kind, RunReport, Sink, Takes, new_token};
use crate::errors::{ErrorTracker, Verdict};
use crate::escape;
use crate::exchange::Provider;
use crate::guard::{self, Decision};
use crate::matcher::{MatcherCtor, MatcherReport, Role, content::ContentMatcher};
use crate::proxy::{Counters, Mode, Proxy, ProxyState, SharedMatcher, SharedWriter, Upstreams};
use crate::redact::body::MediaRange;
use crate::redact::policy::Policy;
use crate::staleness::StaleTake;
use crate::take::files::{LinkedDir, TakesDir, present};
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

/// Value given to each provider's API key variable (e.g. `ANTHROPIC_API_KEY`) during
/// replay when it is unset, so SDKs that refuse to start without a key still run. Replay
/// never sends it anywhere.
pub const REPLAY_PLACEHOLDER_KEY: &str = "retake-replay-placeholder-key";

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

struct Setup {
    backends: Backends,
    policy: Arc<Policy>,
    token: String,
}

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
                eprintln!("retake: {}", escape::text(line));
            }
            i32::from(outcome.failed)
        }),
        Command::Init(args) => init(&args.takes.takes_dir),
        Command::Reap(args) => reap(&args).await,
    };
    result.unwrap_or_else(|e| {
        eprintln!("retake: {}", escape::text(&format!("{e:#}")));
        SETUP_FAILURE
    })
}

fn finalize(
    args: &crate::cli::FinalizeArgs,
    backends: fn(Arc<Policy>, &Path) -> Backends,
) -> anyhow::Result<i32> {
    let config = Config::load(args.config.as_deref())?;
    let policy = Arc::new(Policy::new(&config, None, Vec::new()));
    let store = backends(policy, &args.takes.takes_dir).store;
    let outcome = crate::finalize::from_disk(store.as_ref(), &args.takes.takes_dir)?;
    for line in &outcome.lines {
        eprintln!("retake: {}", escape::text(line));
    }
    Ok(i32::from(outcome.failed))
}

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

fn ls(args: &crate::cli::LsArgs) -> anyhow::Result<i32> {
    let listing = crate::ls::list(&args.takes.takes_dir, SystemTime::now())?;
    warn_of_linked_dirs(&args.takes.takes_dir)?;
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

fn warn_of_linked_dirs(takes_dir: &Path) -> anyhow::Result<()> {
    let linked = crate::leftovers::linked_dirs(takes_dir)
        .map_err(|e| anyhow::anyhow!("cannot list {}: {e}", escape::path(takes_dir)))?;
    for l in linked {
        eprintln!("retake: warning: {l}; the takes in it are not read");
    }
    Ok(())
}

fn show(args: &crate::cli::ShowArgs) -> anyhow::Result<i32> {
    use std::io::Write;
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let options = crate::show::terminal::Options {
        full: args.full,
        exchange: args.exchange,
        color: std::io::stdout().is_terminal() && !no_color,
    };
    let targets = crate::show::resolve(&args.takes.takes_dir, &args.takes_or_ids)?;
    warn_of_linked_dirs(&args.takes.takes_dir)?;
    if targets.is_empty() {
        eprintln!(
            "retake: no takes in {}",
            escape::path(&args.takes.takes_dir)
        );
    }
    let mut stdout = std::io::stdout().lock();
    let mut failed = 0;
    let mut first = true;
    for target in targets {
        let shown = target.and_then(|t| {
            let view =
                crate::show::load(&t, SystemTime::now()).map_err(|e| {
                    match LinkedDir::caused(&e) {
                        true => format!("{e:#}"),
                        false => {
                            escape::line(&format!("cannot read {}: {e:#}", escape::path(&t.path)))
                        }
                    }
                })?;
            match args.exchange {
                Some(n) if !view.exchanges.iter().any(|e| e.index == n) => Err(format!(
                    "{} has no exchange {n} ({})",
                    escape::line(&t.label),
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

async fn reap(args: &crate::cli::ReapArgs) -> anyhow::Result<i32> {
    let client = crate::reap::Client::new(
        destinations(|p| args.record_url(p))?
            .into_iter()
            .map(|(provider, base)| {
                crate::reap::Destination::new(provider, base, |v| std::env::var(v).ok())
            })
            .collect(),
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

/// Where `retake record` sends `provider`'s requests: its `--record-*-url` flag (or the
/// flag's env var), else the base URL variable (e.g. `ANTHROPIC_BASE_URL`) retake itself
/// was started with, else the provider's default. Read before the wrapped command gets
/// its own base URL variable.
///
/// The URL is given as SDKs take it, ending in the provider's
/// [`base_path`](crate::provider::ProviderSpec::base_path) (`/v1` for OpenAI), which is
/// stripped: request paths carry it. A URL that does not end in it is refused, with the
/// reason, and without its userinfo.
pub fn record_destination(
    provider: Provider,
    flag: Option<&str>,
    inherited_base_url: Option<&str>,
) -> Result<String, String> {
    let spec = provider.spec();
    let url = [flag, inherited_base_url]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|url| !url.is_empty())
        .unwrap_or(spec.default_url)
        .trim_end_matches('/');
    match url.strip_suffix(spec.base_path) {
        Some(base) if !base.is_empty() => Ok(base.to_owned()),
        _ => Err(format!(
            "{} must end in {}, as a {} SDK's base URL does",
            crate::redact::policy::without_userinfo(url),
            spec.base_path,
            spec.name
        )),
    }
}

/// The destination of each provider for `retake record` and `retake reap`, given each
/// provider's `--record-*-url` flag. An unusable flag fails the run; an unusable
/// inherited base URL only fails that provider's requests, so a stray `OPENAI_BASE_URL`
/// does not stop a run that never calls OpenAI (decision log row OA3).
fn destinations<'a>(
    flag: impl Fn(Provider) -> Option<&'a str>,
) -> anyhow::Result<Vec<(Provider, Result<String, String>)>> {
    let mut out = Vec::new();
    for &provider in Provider::ALL {
        let spec = provider.spec();
        let flag = flag(provider);
        let inherited = std::env::var(spec.base_url_env).ok();
        let destination = record_destination(provider, flag, inherited.as_deref());
        if let Err(why) = &destination {
            if flag.is_some() {
                anyhow::bail!("--record-{}-url: {why}", spec.prefix);
            }
            eprintln!(
                "retake: warning: {}: {why}; {} requests will fail",
                spec.base_url_env, spec.name
            );
        }
        out.push((provider, destination));
    }
    Ok(out)
}

fn record_upstreams(args: &RecordArgs) -> anyhow::Result<Upstreams> {
    let mut upstreams = Upstreams::default();
    for (provider, destination) in destinations(|p| args.record_url(p))? {
        upstreams.set(provider, destination);
    }
    Ok(upstreams)
}

/// `Anthropic traffic via https://api.anthropic.com, …` for `providers`, with each
/// destination as an SDK takes it.
fn traffic_via(policy: &Policy, upstreams: &Upstreams, providers: &[Provider]) -> String {
    providers
        .iter()
        .filter_map(|&p| {
            let spec = p.spec();
            let base = upstreams.destination(p)?;
            let url = policy.printable(&format!("{base}{}", spec.base_path));
            Some(format!("{} traffic via {url}", spec.name))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

async fn record(args: RecordArgs, setup: Setup) -> anyhow::Result<i32> {
    let backends = &setup.backends;
    let path = take_path(&args.common);
    let upstreams = record_upstreams(&args)?;
    TakesDir::new(&args.common.takes_dir)
        .replaceable(&path)
        .map_err(|e| anyhow::anyhow!("cannot replace {}: {e}", escape::path(&path)))?;
    confirm_replace(&path, args.yes, interactive())?;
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
    let tracker = if args.allow_errors {
        ErrorTracker::keeping_all()
    } else {
        ErrorTracker::new()
    };
    let errors = Some(Arc::new(Mutex::new(tracker)));

    // Never follow a redirect: the client gets the 3xx as the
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
            upstreams: upstreams.clone(),
        },
        Arc::clone(&takes),
        Arc::clone(&setup.policy),
    ));

    let usable: Vec<Provider> = Provider::ALL
        .iter()
        .copied()
        .filter(|&p| upstreams.destination(p).is_some())
        .collect();
    eprintln!(
        "retake: Recording {}",
        traffic_via(&setup.policy, &upstreams, &usable)
    );
    let code = match run_command(&state, &args.common.command, &[]).await? {
        child::Exit::Exited(code) => code,
        child::Exit::NotStarted(code) => {
            discard_partial(&writer, &path).await;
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
                kept: Vec::new(),
            },
        },
        None => Verdict::default(),
    };
    let write_failed = writer
        .lock()
        .ok()
        .and_then(|w| w.as_ref().and_then(|w| w.write_error()));
    let refused = !verdict.refusals.is_empty() || write_failed.is_some();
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
        Some(w) => {
            let footer = TakeFooter::run_exit(code).with_kept_errors(verdict.kept.clone());
            tokio::task::spawn_blocking(move || w.finish(&footer))
                .await
                .map_err(|e| anyhow::anyhow!("take writer panicked: {e}"))
                .and_then(|r| r)
        }
        None => Err(anyhow::anyhow!(
            "take writer is unusable after an earlier panic"
        )),
    };

    let c = &state.counters;
    let write_errors = Counters::get(&c.write_errors);
    let target = if main_unused {
        format!("per-test takes in {}", escape::path(&args.common.takes_dir))
    } else {
        escape::path(&path)
    };
    let mut summary = format!(
        "retake: recorded {} exchange(s) to {target}",
        Counters::get(&c.recorded),
    );
    let seen = traffic_via(&setup.policy, &upstreams, &state.providers_seen());
    if !seen.is_empty() {
        summary.push_str(&format!(" ({seen})"));
    }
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
        eprintln!("retake: {}", escape::text(line));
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
            escape::path(&path)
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
        let e = escape::text(&format!("{e:#}"));
        if refused {
            eprintln!("retake: {}: {e}", escape::path(&path));
        } else {
            eprintln!("retake: could not finish {}: {e}", escape::path(&path));
        }
        failed = true;
    }
    Ok(fail_if(code, failed))
}

async fn replay(args: ReplayArgs, setup: Setup) -> anyhow::Result<i32> {
    let backends = &setup.backends;
    let path = take_path(&args.common);
    let mut stale: Vec<StaleTake> = Vec::new();
    let main = if needs_main_take(&path, &args.common.takes_dir) {
        let (matcher, by_version) = load_main(&path, backends)?;
        stale.extend(by_version.map(|reason| StaleTake {
            path: path.clone(),
            reason,
        }));
        Some(matcher)
    } else {
        None
    };
    let missing = format!(
        "{} does not exist; record it with `retake record`",
        escape::path(&path)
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

    let env: Vec<_> = Provider::ALL
        .iter()
        .map(|p| p.spec().api_key_env)
        .filter(|key| std::env::var_os(key).is_none())
        .map(|key| (key, REPLAY_PLACEHOLDER_KEY.to_owned()))
        .collect();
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
        format!("per-test takes in {}", escape::path(&args.common.takes_dir))
    } else {
        escape::path(&path)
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
        eprintln!("retake: {}", escape::text(line));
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
        stale.extend(report.stale.iter().map(|reason| StaleTake {
            path: path.clone(),
            reason: reason.clone(),
        }));
    }
    stale.extend(run.stale.iter().cloned());
    for take in &stale {
        eprintln!("retake: {}", take.warning());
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

async fn discard_partial(writer: &SharedWriter, path: &Path) {
    let discarded = match writer.lock().ok().and_then(|mut w| w.take()) {
        Some(w) => tokio::task::spawn_blocking(move || w.discard())
            .await
            .map_err(|e| anyhow::anyhow!("take writer panicked: {e}"))
            .and_then(|r| r),
        None => Ok(()),
    };
    let kept = if present(path) {
        format!("{} was left unchanged", escape::path(path))
    } else {
        "no take was written".to_owned()
    };
    eprintln!("retake: nothing recorded: the command could not be started; {kept}");
    if let Err(e) = discarded {
        eprintln!(
            "retake: could not remove {}.partial: {e:#}",
            escape::path(path)
        );
    }
}

fn needs_main_take(path: &Path, takes_dir: &Path) -> bool {
    present(path)
        || !has_any_take(takes_dir)
            && crate::leftovers::linked_dirs(takes_dir).is_ok_and(|l| l.is_empty())
}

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

fn load_main(path: &Path, backends: &Backends) -> anyhow::Result<(SharedMatcher, Option<String>)> {
    let take = backends
        .store
        .load(path)
        .map_err(|e| e.context(format!("cannot load {}", escape::path(path))))?;
    // ADR 0001 item 4: takes are renamed from `.partial` only after the footer is
    // written, so a missing footer means damage, a hand edit or another writer.
    let Some(footer) = &take.footer else {
        anyhow::bail!(
            "{} is incomplete (no footer record); re-record it or repair the file",
            escape::path(path)
        );
    };
    if let Some(warning) = footer.run_warning(path) {
        eprintln!("retake: warning: {warning}");
    }
    if let Some(warning) = take.unfinished_warning(path) {
        eprintln!("retake: warning: {warning}");
    }
    let stale = crate::staleness::by_version(take.header.retake_version.as_deref());
    let matcher = (backends.matcher)(take, &Role::Main)
        .map_err(|e| e.context(format!("cannot load {}", escape::path(path))))?;
    Ok((Arc::new(Mutex::new(matcher)), stale))
}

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

async fn run_command(
    state: &Arc<ProxyState>,
    command: &[std::ffi::OsString],
    extra_env: &[(&str, String)],
) -> anyhow::Result<child::Exit> {
    let proxy = Proxy::start(Arc::clone(state)).await?;
    // ADR 0006 item 2: what a test-runner plugin needs to reach the control endpoints.
    let mut env: Vec<_> = Provider::ALL
        .iter()
        .map(|&p| (p.spec().base_url_env, proxy.base_url(p)))
        .collect();
    env.extend([
        ("RETAKE_URL", format!("http://{}", proxy.addr())),
        ("RETAKE_TOKEN", state.takes.token.clone()),
    ]);
    env.extend(extra_env.iter().cloned());
    let exit = child::run(command, &env).await;
    proxy.stop().await;
    exit
}

fn fail_if(code: i32, retake_failed: bool) -> i32 {
    if code == 0 && retake_failed { 1 } else { code }
}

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
         tests are re-recorded in it or the run makes no requests outside tests (which \
         keeps {session}); otherwise no take is finalized and the run fails"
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

fn confirm_replace(path: &Path, assume_yes: bool, interactive: bool) -> anyhow::Result<()> {
    let Some(existing) = guard::existing_take(path) else {
        return Ok(());
    };
    match guard::decide(true, assume_yes, interactive) {
        Decision::Proceed => Ok(()),
        Decision::Refuse => anyhow::bail!(
            "refusing to replace {} in a non-interactive run; pass --yes or set \
             RETAKE_ASSUME_YES=1 to allow it",
            escape::path(&existing)
        ),
        Decision::Ask => {
            let ok = guard::ask(
                &existing,
                &mut std::io::stdin().lock(),
                &mut std::io::stderr(),
            )?;
            anyhow::ensure!(ok, "not replacing {}", escape::path(&existing));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Provider = Provider::Anthropic;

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
        let ok = |s: &str| Ok(s.to_owned());
        assert_eq!(
            record_destination(A, None, None),
            ok("https://api.anthropic.com")
        );
        assert_eq!(
            record_destination(A, None, Some("")),
            ok("https://api.anthropic.com")
        );
        assert_eq!(
            record_destination(A, None, Some("https://gw.example.com/")),
            ok("https://gw.example.com")
        );
        assert_eq!(
            record_destination(A, Some("http://flag"), Some("https://gw.example.com")),
            ok("http://flag")
        );
    }

    #[test]
    fn openai_destinations_end_in_v1_which_is_stripped() {
        let o = Provider::OpenAi;
        let ok = |s: &str| Ok(s.to_owned());
        assert_eq!(
            record_destination(o, None, None),
            ok("https://api.openai.com")
        );
        assert_eq!(
            record_destination(o, None, Some("http://localhost:11434/v1/")),
            ok("http://localhost:11434")
        );
        assert_eq!(
            record_destination(o, Some("https://gw.example.com/openai/v1"), None),
            ok("https://gw.example.com/openai")
        );
        let err = record_destination(o, Some("https://user:pw@gw.example.com"), None).unwrap_err();
        assert!(err.contains("must end in /v1"), "{err}");
        assert!(!err.contains("pw"), "{err}");
        assert!(record_destination(o, Some("/v1"), None).is_err());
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
