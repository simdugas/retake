//! `retake reap` (ADR 0003 item 9, decision R1): deletes the server-side resources that
//! recordings created and left behind, with the user's own credentials.
//!
//! The worklist is every resource that a `resource` record says was created and none
//! says was deleted or reaped, across the committed takes under the takes directory and
//! `_resource.take` ([`crate::resource`]). Only IDs found in those records are ever
//! deleted. A resource the provider no longer has (404) counts as reaped. A message
//! batch still processing refuses deletion: reap cancels it and tries once more; if it
//! is still cancelling, it stays on the worklist and reap exits 1 (decision RR4).
//! Credentials are `ANTHROPIC_API_KEY`, else `ANTHROPIC_AUTH_TOKEN` (RR5).
//!
//! Committed takes are never modified (RR2). Afterwards `_resource.take` keeps only what
//! is still outstanding, plus `reaped` marks for resources deleted here that a committed
//! take names, so they are not listed again until that take is re-recorded. `retake clean`, by contrast, only deletes local files.

use crate::escape;
use crate::resource::{self, Action, Endpoint, ResourceRecord};
use crate::take::files::TakesDir;
use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::path::Path;
use std::time::Duration;

/// The `anthropic-version` header reap sends.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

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

/// The user's own Anthropic credentials, as the SDK takes them (decision RR5).
#[derive(Clone, PartialEq, Eq)]
pub enum Credential {
    /// `ANTHROPIC_API_KEY`, sent as `x-api-key`.
    ApiKey(String),
    /// `ANTHROPIC_AUTH_TOKEN`, sent as `authorization: Bearer`.
    AuthToken(String),
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Credential::ApiKey(_) => f.write_str("ApiKey(..)"),
            Credential::AuthToken(_) => f.write_str("AuthToken(..)"),
        }
    }
}

impl Credential {
    /// The API key if set and not empty, else the auth token if set and not empty.
    pub fn from_env(api_key: Option<String>, auth_token: Option<String>) -> Option<Credential> {
        let set = |v: Option<String>| v.filter(|v| !v.trim().is_empty());
        set(api_key)
            .map(Credential::ApiKey)
            .or_else(|| set(auth_token).map(Credential::AuthToken))
    }
}

/// Where and how reap talks to the provider.
pub struct Client {
    http: reqwest::Client,
    /// Anthropic base URL, without a trailing `/`.
    pub anthropic: String,
    credential: Option<Credential>,
}

impl Client {
    pub fn new(anthropic: String, credential: Option<Credential>) -> anyhow::Result<Client> {
        // Never follow a redirect: it would send `x-api-key` to another origin.
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| anyhow::anyhow!("cannot build HTTP client: {e}"))?;
        Ok(Client {
            http,
            anthropic,
            credential,
        })
    }

    /// The destination as it may be printed: without the userinfo, which can hold a key.
    pub fn destination(&self) -> String {
        crate::redact::policy::without_userinfo(&self.anthropic)
    }

    async fn send(&self, (method, path): (&str, &str), id: &str) -> Result<u16, String> {
        let url = format!("{}{}", self.anthropic, resource::fill(path, id));
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
        let mut request = self
            .http
            .request(method, &url)
            .header("anthropic-version", ANTHROPIC_VERSION);
        request = match &self.credential {
            Some(Credential::ApiKey(key)) => request.header("x-api-key", key),
            Some(Credential::AuthToken(token)) => request.bearer_auth(token),
            None => request,
        };
        let resp = request
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        Ok(resp.status().as_u16())
    }

    /// Deletes one resource of endpoint `e`, cancelling it first if it needs that.
    pub async fn reap(&self, e: &Endpoint, id: &str) -> Reaped {
        let status = match self.send(e.delete, id).await {
            Ok(s) => s,
            Err(why) => return Reaped::Failed(why),
        };
        match (status, e.cancel) {
            (200..=299, _) => Reaped::Deleted,
            (404, _) => Reaped::AlreadyGone,
            (400..=499, Some(cancel)) if status != 401 && status != 403 => {
                match self.send(cancel, id).await {
                    Ok(200..=299) => {}
                    Ok(404) => return Reaped::AlreadyGone,
                    Ok(s) => return Reaped::Failed(format!("delete: {status}, cancel: {s}")),
                    Err(why) => return Reaped::Failed(why),
                }
                match self.send(e.delete, id).await {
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
    if client.credential.is_none() {
        anyhow::bail!(
            "neither ANTHROPIC_API_KEY nor ANTHROPIC_AUTH_TOKEN is set; reap deletes with \
             your own credentials"
        );
    }
    match crate::guard::decide(true, options.assume_yes, options.interactive) {
        crate::guard::Decision::Proceed => {}
        crate::guard::Decision::Refuse => anyhow::bail!(
            "refusing to delete provider resources in a non-interactive run; pass --yes or \
             set RETAKE_ASSUME_YES=1 to allow it"
        ),
        crate::guard::Decision::Ask => {
            let prompt = format!(
                "retake: delete these {} resource(s) via {}? [y/N] ",
                plan.outstanding.len(),
                client.destination()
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
        let result = match resource::endpoint(&r.provider, &r.kind) {
            None => Reaped::Failed(format!(
                "Retake cannot delete {} {}",
                escape::line(&r.provider),
                escape::line(&r.kind)
            )),
            Some(_) if !safe_id(&r.id) => Reaped::Failed("not a valid ID".into()),
            Some(e) => client.reap(e, &r.id).await,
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
        let client = Client::new(format!("http://user:{secret}@127.0.0.1:{port}"), None).unwrap();
        assert_eq!(client.destination(), format!("http://127.0.0.1:{port}"));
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
        let key = Credential::ApiKey("retake-test-token-not-real".into());
        let client = Client::new(provider.uri(), Some(key)).unwrap();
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

    #[test]
    fn credentials_prefer_the_api_key_and_skip_empty_values() {
        let c = |k: Option<&str>, t: Option<&str>| {
            Credential::from_env(k.map(Into::into), t.map(Into::into))
        };
        assert_eq!(
            c(Some("k"), Some("t")),
            Some(Credential::ApiKey("k".into()))
        );
        assert_eq!(
            c(Some(""), Some("t")),
            Some(Credential::AuthToken("t".into()))
        );
        assert_eq!(c(None, Some("t")), Some(Credential::AuthToken("t".into())));
        assert_eq!(c(None, Some(" ")), None);
        assert_eq!(format!("{:?}", c(Some("secret"), None)), "Some(ApiKey(..))");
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
