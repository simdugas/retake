//! `retake reap` (ADR 0003 item 9, decision R1): deletes the server-side resources that
//! recordings created and left behind, with the user's own credentials.
//!
//! The worklist is every resource that a `resource` record says was created and none
//! says was deleted or reaped, across the committed takes under the takes directory and
//! `_resource.take` ([`crate::resource`]). Only IDs found in those records are ever
//! deleted. A resource the provider no longer has (404) counts as reaped. A message
//! batch still processing refuses deletion: reap cancels it and tries once more; if it
//! is still cancelling, it stays on the worklist and reap exits 1 (decision RR4).
//! Credentials are each provider's own, as its SDKs take them
//! ([`ProviderSpec::credentials`](crate::provider::ProviderSpec::credentials), RR5):
//! `ANTHROPIC_API_KEY`, else `ANTHROPIC_AUTH_TOKEN`; `OPENAI_API_KEY`. A provider with
//! resources to delete and no credential or usable destination only fails its own
//! deletions; reap goes ahead with the other providers' (decision log row OA13).
//!
//! Committed takes are never modified (RR2). Afterwards `_resource.take` keeps only what
//! is still outstanding, plus `reaped` marks for resources deleted here that a committed
//! take names, so they are not listed again until that take is re-recorded. `retake clean`, by contrast, only deletes local files.

use crate::escape;
use crate::exchange::Provider;
use crate::resource::{self, Action, Endpoint, ResourceRecord};
use crate::take::files::TakesDir;
use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::path::Path;
use std::time::Duration;

type Key = (String, String, String);

fn key(r: &ResourceRecord) -> Key {
    (r.provider.clone(), r.kind.clone(), r.id.clone())
}

/// What reap found under a takes directory.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// Outstanding resources, in order of first creation.
    pub outstanding: Vec<Entry>,
    worklist: Vec<ResourceRecord>,
    committed: BTreeSet<Key>,
    /// Takes whose resource records could not be read, linked ones included.
    pub warnings: Vec<String>,
}

/// One outstanding resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub record: ResourceRecord,
    /// Listed in `_resource.take` rather than in a committed take.
    pub in_worklist: bool,
}

impl Entry {
    /// The line listing it, with the take's strings escaped (ADR 0015 item 7).
    pub fn describe(&self) -> String {
        let r = &self.record;
        let mut place = Vec::new();
        if self.in_worklist {
            place.push(resource::RESOURCE_TAKE.to_owned());
        }
        if let Some(take) = &r.take {
            place.push(format!("from {}", escape::line(take)));
        }
        if let Some(n) = r.exchange {
            place.push(format!("exchange {n}"));
        }
        format!(
            "{} {} ({})",
            escape::line(&r.kind),
            escape::line(&r.id),
            place.join(", ")
        )
    }
}

/// Reads the resource records under `dir`.
pub fn plan(dir: &Path) -> anyhow::Result<Plan> {
    let mut plan = Plan::default();
    let worklist_path = dir.join(resource::RESOURCE_TAKE);
    let listed = |e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir));
    let linked = crate::leftovers::linked_dirs(dir).map_err(listed)?;
    plan.warnings.extend(
        linked
            .iter()
            .map(|l| format!("{l}; the resources in it are not listed")),
    );
    plan.warnings.extend(
        crate::leftovers::linked_takes(dir)
            .map_err(listed)?
            .iter()
            .map(|l| {
                let link = crate::take::files::linked(l);
                format!("{link}; the resources in it are not listed")
            }),
    );
    let mut takes = crate::leftovers::files_ending(dir, ".take").map_err(listed)?;
    takes.retain(|p| p != &worklist_path);
    let files = TakesDir::new(dir);
    let mut committed = Vec::new();
    for take in &takes {
        match resource::read(&files, take) {
            Ok((test_id, records)) => {
                let label = resource::label(take, dir);
                committed.extend(records.into_iter().map(|mut r| {
                    r.take = Some(label.clone());
                    r.test_id = test_id.clone();
                    r
                }));
            }
            Err(e) => plan.warnings.push(format!("{e:#}")),
        }
    }
    // ADR 0003 item 10: a linked `_resource.take` is refused wherever the link leads.
    if crate::take::files::present(&worklist_path) {
        plan.worklist = resource::read(&files, &worklist_path)?.1;
    }
    plan.committed = committed
        .iter()
        .filter(|r| r.action == Action::Created)
        .map(key)
        .collect();
    plan.outstanding = resource::outstanding(committed.iter().chain(&plan.worklist))
        .into_iter()
        .map(|record| Entry {
            in_worklist: !plan.committed.contains(&key(&record)),
            record,
        })
        .collect();
    Ok(plan)
}

/// What deleting one resource did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reaped {
    Deleted,
    /// The provider answered 404.
    AlreadyGone,
    /// Cancelled, but not deletable yet; still outstanding.
    Pending(String),
    /// Still outstanding.
    Failed(String),
}

impl Reaped {
    fn settled(&self) -> bool {
        matches!(self, Reaped::Deleted | Reaped::AlreadyGone)
    }
}

/// Where and how reap reaches one provider.
pub struct Destination {
    pub provider: Provider,
    /// The base URL, without a trailing `/` and the provider's
    /// [`base_path`](crate::provider::ProviderSpec::base_path), or why the configured
    /// one cannot be used.
    pub base: Result<String, String>,
    /// The credential's header and every other header reap sends. Holds a secret.
    headers: Vec<(&'static str, String)>,
    /// Whether a credential was found.
    authenticated: bool,
}

impl std::fmt::Debug for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Destination")
            .field("provider", &self.provider)
            .field("base", &self.base)
            .field("authenticated", &self.authenticated)
            .finish_non_exhaustive()
    }
}

impl Destination {
    /// `provider`'s destination, with the credential and headers its spec names read
    /// through `env`. Values that are empty or only whitespace count as unset.
    pub fn new(
        provider: Provider,
        base: Result<String, String>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Destination {
        let spec = provider.spec();
        let set = |name: &str| env(name).filter(|v| !v.trim().is_empty());
        let credential = spec.credentials.iter().find_map(|c| {
            let value = set(c.env)?;
            Some((
                c.header,
                if c.bearer {
                    format!("Bearer {value}")
                } else {
                    value
                },
            ))
        });
        let authenticated = credential.is_some();
        let mut headers: Vec<(&'static str, String)> = credential.into_iter().collect();
        headers.extend(spec.reap_headers.iter().map(|&(h, v)| (h, v.to_owned())));
        headers.extend(
            spec.env_headers
                .iter()
                .filter_map(|&(var, h)| Some((h, set(var)?))),
        );
        Destination {
            provider,
            base,
            headers,
            authenticated,
        }
    }

    /// Why reap cannot delete this provider's resources, if it cannot.
    fn blocked(&self) -> Option<String> {
        let spec = self.provider.spec();
        if let Err(why) = &self.base {
            return Some(why.clone());
        }
        if self.authenticated {
            return None;
        }
        let names: Vec<&str> = spec.credentials.iter().map(|c| c.env).collect();
        let unset = match names.as_slice() {
            [one] => format!("{one} is not set"),
            _ => format!("neither {} is set", names.join(" nor ")),
        };
        Some(format!("{unset}; reap deletes with your own credentials"))
    }

    /// The destination as it may be printed: as an SDK takes it, without the userinfo,
    /// which can hold a key.
    pub fn printable(&self) -> String {
        let base = self.base.as_deref().unwrap_or_default();
        let url = format!("{base}{}", self.provider.spec().base_path);
        crate::redact::policy::without_userinfo(&url)
    }
}

/// Where and how reap talks to the providers.
pub struct Client {
    http: reqwest::Client,
    destinations: Vec<Destination>,
}

impl Client {
    pub fn new(destinations: Vec<Destination>) -> anyhow::Result<Client> {
        // Never follow a redirect: it would send the credential to another origin.
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| anyhow::anyhow!("cannot build HTTP client: {e}"))?;
        Ok(Client { http, destinations })
    }

    /// `provider`'s destination, if the client has one.
    pub fn destination(&self, provider: Provider) -> Option<&Destination> {
        self.destinations.iter().find(|d| d.provider == provider)
    }

    async fn send(
        &self,
        to: &Destination,
        (method, path): (&str, &str),
        id: &str,
    ) -> Result<u16, String> {
        let base = to.base.as_deref().map_err(|why| why.to_owned())?;
        let url = format!("{base}{}", resource::fill(path, id));
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
        let mut request = self.http.request(method, &url);
        for (name, value) in &to.headers {
            request = request.header(*name, value);
        }
        let resp = request
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        Ok(resp.status().as_u16())
    }

    /// Deletes one resource of endpoint `e`, cancelling it first if it needs that.
    pub async fn reap(&self, e: &Endpoint, id: &str) -> Reaped {
        let Some(to) = self.destination(e.provider) else {
            return Reaped::Failed(format!("no {} destination", e.provider.spec().name));
        };
        let status = match self.send(to, e.delete, id).await {
            Ok(s) => s,
            Err(why) => return Reaped::Failed(why),
        };
        match (status, e.cancel) {
            (200..=299, _) => Reaped::Deleted,
            (404, _) => Reaped::AlreadyGone,
            (400..=499, Some(cancel)) if status != 401 && status != 403 => {
                match self.send(to, cancel, id).await {
                    Ok(200..=299) => {}
                    Ok(404) => return Reaped::AlreadyGone,
                    Ok(s) => return Reaped::Failed(format!("delete: {status}, cancel: {s}")),
                    Err(why) => return Reaped::Failed(why),
                }
                match self.send(to, e.delete, id).await {
                    Ok(200..=299) => Reaped::Deleted,
                    Ok(404) => Reaped::AlreadyGone,
                    Ok(_) => Reaped::Pending(
                        "cancelled but still processing, so not deleted yet; run \
                         `retake reap` again later"
                            .into(),
                    ),
                    Err(why) => Reaped::Failed(why),
                }
            }
            (s, _) => Reaped::Failed(format!("the provider answered {s}")),
        }
    }
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The options of one `retake reap` run.
pub struct Options {
    pub dry_run: bool,
    pub assume_yes: bool,
    pub interactive: bool,
}

/// `retake reap`. Returns the exit code: 1 when a resource is still outstanding
/// afterwards (a deletion failed, or a batch is still cancelling, decision RR4).
pub async fn run(
    dir: &Path,
    client: &Client,
    options: &Options,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> anyhow::Result<i32> {
    let plan = plan(dir)?;
    for w in &plan.warnings {
        writeln!(out, "retake: warning: {}", escape::text(w))?;
    }
    if plan.outstanding.is_empty() {
        writeln!(
            out,
            "retake: no outstanding resources in {}",
            crate::escape::path(dir)
        )?;
        if !options.dry_run {
            compact(dir, &plan, &BTreeSet::new())?;
        }
        return Ok(0);
    }
    writeln!(
        out,
        "retake: {} outstanding resource(s) in {}:",
        plan.outstanding.len(),
        crate::escape::path(dir)
    )?;
    for entry in &plan.outstanding {
        writeln!(out, "retake:   {}", entry.describe())?;
    }
    if options.dry_run {
        writeln!(out, "retake: dry run; nothing deleted")?;
        return Ok(0);
    }
    // Decision log row OA13: a provider reap cannot reach fails only its own resources.
    let mut blocked: Vec<(Provider, String)> = Vec::new();
    let mut reachable: Vec<&Destination> = Vec::new();
    for &provider in Provider::ALL {
        if !plan
            .outstanding
            .iter()
            .any(|e| e.record.provider == provider.prefix())
        {
            continue;
        }
        match client.destination(provider) {
            Some(d) => match d.blocked() {
                Some(why) => blocked.push((provider, why)),
                None => reachable.push(d),
            },
            None => blocked.push((provider, "no destination is configured".to_owned())),
        }
    }
    if reachable.is_empty() && !blocked.is_empty() {
        let reasons: Vec<&str> = blocked.iter().map(|(_, why)| why.as_str()).collect();
        anyhow::bail!("{}", reasons.join("; and "));
    }
    for (provider, why) in &blocked {
        let name = provider.spec().name;
        writeln!(out, "retake: error: cannot delete {name} resources: {why}")?;
    }
    let to_delete = plan
        .outstanding
        .iter()
        .filter(|e| !blocked.iter().any(|(p, _)| e.record.provider == p.prefix()))
        .count();
    match crate::guard::decide(true, options.assume_yes, options.interactive) {
        crate::guard::Decision::Proceed => {}
        crate::guard::Decision::Refuse => anyhow::bail!(
            "refusing to delete provider resources in a non-interactive run; pass --yes or \
             set RETAKE_ASSUME_YES=1 to allow it"
        ),
        crate::guard::Decision::Ask => {
            let via: Vec<String> = reachable.iter().map(|d| d.printable()).collect();
            let prompt = format!(
                "retake: delete these {to_delete} resource(s) via {}? [y/N] ",
                via.join(" and ")
            );
            if !crate::guard::confirm(&prompt, input, out)? {
                writeln!(out, "retake: nothing deleted")?;
                return Ok(0);
            }
        }
    }
    let mut settled = BTreeSet::new();
    let (mut failed, mut pending) = (0, 0);
    for entry in &plan.outstanding {
        let r = &entry.record;
        let what = format!("{} {}", escape::line(&r.kind), escape::line(&r.id));
        let why_blocked = blocked.iter().find(|(p, _)| r.provider == p.prefix());
        let result = match (resource::endpoint(&r.provider, &r.kind), why_blocked) {
            (None, _) => Reaped::Failed(format!(
                "Retake cannot delete {} {}",
                escape::line(&r.provider),
                escape::line(&r.kind)
            )),
            (Some(_), Some((_, why))) => Reaped::Failed(why.clone()),
            (Some(_), None) if !safe_id(&r.id) => Reaped::Failed("not a valid ID".into()),
            (Some(e), None) => client.reap(e, &r.id).await,
        };
        match &result {
            Reaped::Deleted => writeln!(out, "retake: deleted {what}")?,
            Reaped::AlreadyGone => writeln!(out, "retake: {what} was already deleted (404)")?,
            Reaped::Pending(why) => {
                pending += 1;
                writeln!(out, "retake: {what}: {why}")?
            }
            Reaped::Failed(why) => {
                failed += 1;
                writeln!(out, "retake: could not delete {what}: {why}")?
            }
        }
        if result.settled() {
            settled.insert(key(r));
        }
    }
    compact(dir, &plan, &settled)?;
    writeln!(
        out,
        "retake: reaped {} of {} resource(s)",
        settled.len(),
        plan.outstanding.len()
    )?;
    if pending > 0 {
        writeln!(
            out,
            "retake: {pending} batch(es) still cancelling; run `retake reap` again later"
        )?;
    }
    Ok(i32::from(failed + pending > 0))
}

fn compact(dir: &Path, plan: &Plan, settled: &BTreeSet<Key>) -> anyhow::Result<()> {
    let file = dir.join(resource::RESOURCE_TAKE);
    if plan.worklist.is_empty() && settled.iter().all(|k| !plan.committed.contains(k)) {
        return Ok(());
    }
    let still: BTreeSet<Key> = plan
        .outstanding
        .iter()
        .map(|e| key(&e.record))
        .filter(|k| !settled.contains(k))
        .collect();
    let mut kept: Vec<ResourceRecord> = plan
        .worklist
        .iter()
        .filter(|r| match r.action {
            Action::Created => still.contains(&key(r)),
            Action::Deleted | Action::Reaped => plan.committed.contains(&key(r)),
        })
        .cloned()
        .collect();
    for entry in &plan.outstanding {
        let r = &entry.record;
        if settled.contains(&key(r)) && plan.committed.contains(&key(r)) {
            kept.push(ResourceRecord {
                exchange: None,
                action: Action::Reaped,
                ..r.clone()
            });
        }
    }
    resource::rewrite(&file, &kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_destination_and_errors_never_show_its_userinfo() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ_-xyz";
        let base = format!("http://user:{secret}@127.0.0.1:{port}");
        let to = Destination::new(Provider::Anthropic, Ok(base), |_| None);
        assert_eq!(to.printable(), format!("http://127.0.0.1:{port}"));
        let client = Client::new(vec![to]).unwrap();
        let file = resource::endpoint("anthropic", "file").unwrap();
        let Reaped::Failed(why) = client.reap(file, "file_1").await else {
            panic!("nothing listens on {port}");
        };
        assert!(!why.contains(&secret[13..]), "{why}");
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let elsewhere = MockServer::start().await;
        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&elsewhere)
            .await;
        let provider = MockServer::start().await;
        Mock::given(method("DELETE"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/v1/files/f", elsewhere.uri())),
            )
            .mount(&provider)
            .await;
        let key = |v: &str| (v == "ANTHROPIC_API_KEY").then(|| "retake-test-not-real".to_owned());
        let to = Destination::new(Provider::Anthropic, Ok(provider.uri()), key);
        let client = Client::new(vec![to]).unwrap();
        let file = resource::endpoint("anthropic", "file").unwrap();
        let reaped = client.reap(file, "file_1").await;
        let received = elsewhere.received_requests().await.unwrap();
        assert!(
            received.is_empty(),
            "the redirect target received {:?}",
            received.first().map(|r| &r.headers)
        );
        assert_eq!(reaped, Reaped::Failed("the provider answered 307".into()));
    }

    fn env<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn anthropic_credentials_prefer_the_api_key_and_skip_empty_values() {
        let a = |vars: &[(&str, &str)]| {
            Destination::new(Provider::Anthropic, Ok("http://a".into()), env(vars)).headers
        };
        let version = ("anthropic-version", "2023-06-01".to_owned());
        assert_eq!(
            a(&[("ANTHROPIC_API_KEY", "k"), ("ANTHROPIC_AUTH_TOKEN", "t")]),
            [("x-api-key", "k".to_owned()), version.clone()]
        );
        assert_eq!(
            a(&[("ANTHROPIC_API_KEY", ""), ("ANTHROPIC_AUTH_TOKEN", "t")]),
            [("authorization", "Bearer t".to_owned()), version.clone()]
        );
        assert_eq!(a(&[("ANTHROPIC_AUTH_TOKEN", " ")]), [version]);
        let none = Destination::new(Provider::Anthropic, Ok("http://a".into()), env(&[]));
        assert_eq!(
            none.blocked().as_deref(),
            Some(
                "neither ANTHROPIC_API_KEY nor ANTHROPIC_AUTH_TOKEN is set; reap deletes with \
                 your own credentials"
            )
        );
        let key = Destination::new(
            Provider::Anthropic,
            Ok("http://a".into()),
            env(&[("ANTHROPIC_API_KEY", "secret")]),
        );
        assert!(!format!("{key:?}").contains("secret"), "{key:?}");
    }

    #[test]
    fn openai_credentials_are_a_bearer_key_with_organization_and_project() {
        let vars = [
            ("OPENAI_API_KEY", "k"),
            ("OPENAI_ORG_ID", "org-1"),
            ("OPENAI_PROJECT_ID", "proj_1"),
        ];
        let to = Destination::new(Provider::OpenAi, Ok("http://o".into()), env(&vars));
        assert_eq!(
            to.headers,
            [
                ("authorization", "Bearer k".to_owned()),
                ("openai-organization", "org-1".to_owned()),
                ("openai-project", "proj_1".to_owned()),
            ]
        );
        assert_eq!(to.blocked(), None);
        assert_eq!(to.printable(), "http://o/v1");
        let none = Destination::new(Provider::OpenAi, Ok("http://o".into()), env(&[]));
        assert_eq!(
            none.blocked().as_deref(),
            Some("OPENAI_API_KEY is not set; reap deletes with your own credentials")
        );
        let bad = Destination::new(Provider::OpenAi, Err("no /v1".into()), env(&vars));
        assert_eq!(bad.blocked().as_deref(), Some("no /v1"));
    }

    #[test]
    fn ids_must_be_one_plain_path_segment() {
        assert!(safe_id("file_011CNha8iCJcU1wXNR6q4V8w"));
        assert!(safe_id("msgbatch-01"));
        for bad in ["", "../x", "a/b", "a?b", "a b", "[REDACTED_1]"] {
            assert!(!safe_id(bad), "{bad}");
        }
    }
}
