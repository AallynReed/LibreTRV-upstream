//! trvd's login endpoint, account page and HTTP API (`listen.auth`, `auth.mode: libre`), plain HTTP behind
//! Caddy or `tailscale serve`.

pub(crate) mod api;
mod client;
mod form;
pub(crate) mod launcher;
mod page;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use ipnet::IpNet;
use libretrv_admin::http::{self, Method, Request, Response};
use libretrv_store::auth::{Login, SignedUp};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use crate::identity::tickets::{self, Holder};
use crate::identity::{self, Lookup, SignUpError, Verdict, password};
use crate::net::{PerAddress, canonical_ip};
use crate::server::Shared;
use form::Form;
use page::{Notice, page};

/// Failed password checks an address may make in a minute.
pub(crate) const FAILURES_PER_MINUTE: usize = 5;

/// Sign-ups an address may post in an hour.
pub(crate) const SIGN_UPS_PER_HOUR: usize = 10;

/// Kept sign-ins an address may use or end in a minute.
const TOKENS_PER_MINUTE: usize = 30;

/// argon2 hashes at once.
const HASHING: usize = 2;

/// Requests served at once; more wait in the listen queue.
const CONNECTIONS: usize = 64;

/// What the endpoint's connections share.
struct Web {
    failures: PerAddress,
    sign_ups: PerAddress,
    tokens: PerAddress,
    hashing: Semaphore,
    api: api::Api,
    downloads: client::Downloads,
}

/// Serves `listener` until trvd shuts down.
pub(crate) fn serve(shared: &Arc<Shared>, listener: TcpListener) {
    let web = Arc::new(Web {
        failures: PerAddress::new(Duration::from_secs(60), FAILURES_PER_MINUTE),
        sign_ups: PerAddress::new(Duration::from_secs(3600), SIGN_UPS_PER_HOUR),
        tokens: PerAddress::new(Duration::from_secs(60), TOKENS_PER_MINUTE),
        hashing: Semaphore::new(HASHING),
        api: api::Api::default(),
        downloads: client::Downloads::default(),
    });
    let connections = Arc::new(Semaphore::new(CONNECTIONS));
    let task_shared = Arc::clone(shared);
    shared.tracker.spawn(async move {
        let shared = task_shared;
        loop {
            let Ok(permit) = Arc::clone(&connections).acquire_owned().await else {
                break;
            };
            let accepted = tokio::select! {
                () = shared.shutdown.cancelled() => break,
                accepted = listener.accept() => accepted,
            };
            match accepted {
                Ok((stream, peer)) => {
                    let ip = canonical_ip(peer.ip());
                    if !shared.acl.allows(ip) {
                        debug!(peer = %ip, "login endpoint: source not in access.allowed_cidrs");
                        continue;
                    }
                    if shared.moderation.denies(ip) {
                        debug!("login endpoint: the address is denied");
                        continue;
                    }
                    let (shared, web) = (Arc::clone(&shared), Arc::clone(&web));
                    shared.tracker.clone().spawn(async move {
                        answer(&shared, &web, stream, peer, permit).await;
                    });
                }
                Err(error) => {
                    warn!(%error, "login endpoint: accept failed; retrying");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        debug!("login endpoint closed");
    });
}

/// `permit` is one of [`CONNECTIONS`]; a download gives it back, so that players can sign in
/// while others fetch the client.
async fn answer(
    shared: &Arc<Shared>,
    web: &Web,
    mut stream: TcpStream,
    peer: SocketAddr,
    permit: OwnedSemaphorePermit,
) {
    let response = match http::read_request(&mut stream).await {
        Ok(request) => {
            let client = client_address(peer.ip(), &request, &shared.auth.trusted_proxies);
            // Behind a proxy only now is it known who asks.
            if shared.moderation.denies(client) {
                debug!("login endpoint: the address is denied");
                return;
            }
            let folder = (shared.launcher.as_ref()).and_then(|launcher| launcher.client_folder());
            if let Some((folder, asked)) = folder.zip(client::asked(&request.path)) {
                drop(permit);
                let asked = (&request, asked);
                client::answer(&web.downloads, folder, client, asked, &mut stream).await;
                let _ = stream.shutdown().await;
                return;
            }
            let response = route(shared, web, client, &request).await;
            debug!(path = %request.path, status = response.status, "login endpoint");
            response
        }
        Err(http::ParseError::Closed) => return,
        Err(error) => Response::text(error.status(), error.to_string()),
    };
    let _ = stream.write_all(&response.to_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The address the request is from: the peer, or, when the peer is a trusted proxy, the
/// right-most address of `X-Forwarded-For` that is not one.
fn client_address(peer: IpAddr, request: &Request, trusted: &[IpNet]) -> IpAddr {
    let peer = canonical_ip(peer);
    let is_trusted = |ip: &IpAddr| trusted.iter().any(|net| net.contains(ip));
    if !is_trusted(&peer) {
        return peer;
    }
    let Some(forwarded) = request.header("x-forwarded-for") else {
        return peer;
    };
    forwarded
        .rsplit(',')
        .map_while(|hop| hop.trim().parse::<IpAddr>().ok().map(canonical_ip))
        .find(|ip| !is_trusted(ip))
        .unwrap_or(peer)
}

async fn route(shared: &Arc<Shared>, web: &Web, client: IpAddr, request: &Request) -> Response {
    if let Some(answer) = api::route(shared, &web.api, client, request).await {
        return answer;
    }
    let rules = shared.sign_up_rules();
    let form = shared.auth.web_signup.then_some(rules);
    match (request.method, request.path.as_str()) {
        (Method::Get, "/launcher.json") => for_any_site(launcher::details(shared)),
        (Method::Post, path @ ("/launcher/signin" | "/launcher/resume" | "/launcher/signout")) => {
            let form = Form::parse(&request.body);
            let answer = match path {
                "/launcher/signin" => launcher::sign_in(shared, web, client, &form).await,
                _ if !web.tokens.take(client, Instant::now()).passed => launcher::too_many(),
                "/launcher/resume" => launcher::resume(shared, client, &form).await,
                _ => launcher::sign_out(shared, &form).await,
            };
            for_own_sites(answer, request, &shared.auth.api.sites)
        }
        (Method::Post, "/launcher/register") => {
            launcher::register(shared, web, client, &Form::parse(&request.body)).await
        }
        (Method::Get, "/") => page(200, form, &Notice::None),
        (Method::Post, "/auth/v1_2") => {
            login(shared, web, client, &Form::parse(&request.body)).await
        }
        (Method::Post, "/register") if form.is_some() => {
            let (status, notice) = sign_up(shared, web, client, &Form::parse(&request.body)).await;
            page(status, form, &notice.as_notice())
        }
        (Method::Post, "/password") => {
            let (status, notice) =
                change_password(shared, web, client, &Form::parse(&request.body)).await;
            page(status, form, &notice.as_notice())
        }
        _ => Response::text(404, "not found"),
    }
}

/// `answer`, which a page of `sites` alone may read (`api.sites`): what a sign-in gives plays as
/// its player.
fn for_own_sites(answer: Response, request: &Request, sites: &[String]) -> Response {
    let answer = answer.with_header("Vary", "Origin");
    let origin = request.header("origin");
    match origin.filter(|origin| sites.iter().any(|site| site == origin)) {
        Some(origin) => answer.with_header("Access-Control-Allow-Origin", origin.to_owned()),
        None => answer,
    }
}

/// `answer`, which a page of any site may read: no cookie signs anyone in here.
fn for_any_site(answer: Response) -> Response {
    answer.with_header("Access-Control-Allow-Origin", "*")
}

/// The answer to a refused login: the same for every reason.
fn refused() -> Response {
    Response::text(401, "").with_header("X-trionworlds-error", "LOGIN_FAILED")
}

/// A ticket as the login window takes it.
fn ticket_answer(ticket: &libretrv_codec::LocalTicket) -> Response {
    Response::text(200, ticket.text().expose().clone())
}

impl Web {
    /// Whether `password` matches `hash` (none: an unknown name), hashed on a blocking thread
    /// with at most [`HASHING`] at once.
    async fn verify(&self, typed: &str, hash: Option<String>) -> bool {
        let Ok(_turn) = self.hashing.acquire().await else {
            return false;
        };
        let typed = Zeroizing::new(typed.to_owned());
        tokio::task::spawn_blocking(move || password::verify(&typed, hash.as_deref()))
            .await
            .unwrap_or(false)
    }

    /// The hash of `password`, made as [`Web::verify`] runs.
    async fn hash(&self, typed: &str) -> Option<String> {
        let _turn = self.hashing.acquire().await.ok()?;
        let typed = Zeroizing::new(typed.to_owned());
        tokio::task::spawn_blocking(move || password::hash(&typed).ok())
            .await
            .ok()
            .flatten()
    }
}

/// A password check of `login_name` from `client`: the verdict, or `None` when the address is
/// past its limit or trvd failed. A failure counts against the address.
async fn check(
    shared: &Arc<Shared>,
    web: &Web,
    client: IpAddr,
    login_name: &str,
    typed: &str,
) -> Option<(Verdict, Option<Login>)> {
    if web.failures.full(client, Instant::now()) {
        info!(peer = %client, "login endpoint: an address past its failed checks; refused unhashed");
        return None;
    }
    let now = time::OffsetDateTime::now_utc();
    let name = login_name.to_owned();
    let looked = shared
        .store
        .call(move |store| identity::look_up(store, &name, now))
        .await;
    let login = match looked {
        Ok(Ok(Lookup::Check(login))) => login,
        Ok(Ok(Lookup::Locked(_))) => {
            web.failures.note(client, Instant::now());
            return Some((Verdict::Locked, None));
        }
        _ => return None,
    };
    let matched = web
        .verify(
            typed,
            login.as_ref().map(|login| login.password_hash.clone()),
        )
        .await;
    let kept = login.clone();
    let verdict = shared
        .store
        .call(move |store| identity::conclude(store, login, matched, now))
        .await
        .ok()?
        .ok()?;
    if matches!(verdict, Verdict::Refused | Verdict::Locked) {
        web.failures.note(client, Instant::now());
    }
    Some((verdict, kept))
}

async fn login(shared: &Arc<Shared>, web: &Web, client: IpAddr, form: &Form) -> Response {
    let Some(key) = shared.auth.ticket_key.clone() else {
        return Response::text(503, "auth.mode is glyph");
    };
    let (Some(login_name), Some(typed)) = (form.get("username"), form.get("password")) else {
        return refused();
    };
    if web.failures.full(client, Instant::now()) {
        info!(peer = %client, "login endpoint: an address past its failed checks; refused unhashed");
        return refused();
    }
    let now = time::OffsetDateTime::now_utc();
    let name = login_name.to_owned();
    let looked = shared
        .store
        .call(move |store| identity::look_up(store, &name, now))
        .await;
    let login = match looked {
        Ok(Ok(Lookup::Check(Some(login)))) => login,
        Ok(Ok(Lookup::Check(None))) => {
            return begin_sign_up(shared, web, client, login_name, typed).await;
        }
        Ok(Ok(Lookup::Locked(login))) => {
            web.failures.note(client, Instant::now());
            return match reset(shared, web, client, &login, typed).await {
                Some(answer) => answer,
                None => refused(),
            };
        }
        _ => return refused(),
    };
    let matched = web.verify(typed, Some(login.password_hash.clone())).await;
    if !matched && let Some(answer) = reset(shared, web, client, &login, typed).await {
        web.failures.note(client, Instant::now());
        return answer;
    }
    let kept = login.clone();
    let verdict = shared
        .store
        .call(move |store| identity::conclude(store, Some(login), matched, now))
        .await;
    match verdict {
        Ok(Ok(Verdict::Accepted(login))) => issue(shared, &key, client, &login, None).await,
        Ok(Ok(Verdict::NotAuthorized { account, reason })) => {
            info!(account = %account, reason, "login endpoint: the right password, not authorized");
            match tickets::not_authorized(&key, Holder::from(&kept), now) {
                Ok(ticket) => ticket_answer(&ticket),
                Err(_) => refused(),
            }
        }
        _ => {
            web.failures.note(client, Instant::now());
            refused()
        }
    }
}

/// A ticket for `login`, bound to `client` when tickets are bound; a reset ticket with the hash of
/// the new password (`resets`).
async fn issue(
    shared: &Arc<Shared>,
    key: &Arc<Zeroizing<Vec<u8>>>,
    client: IpAddr,
    login: &Login,
    resets: Option<String>,
) -> Response {
    match make_ticket(shared, key, client, login, resets).await {
        Some(ticket) => ticket_answer(&ticket),
        None => Response::text(503, "the server failed"),
    }
}

/// The ticket that [`issue`] answers with.
async fn make_ticket(
    shared: &Arc<Shared>,
    key: &Arc<Zeroizing<Vec<u8>>>,
    client: IpAddr,
    login: &Login,
    resets: Option<String>,
) -> Option<libretrv_codec::LocalTicket> {
    let when = (time::OffsetDateTime::now_utc(), shared.auth.ticket_lifetime);
    let bound = shared.auth.bind_address.then_some(client);
    let (key, login) = (Arc::clone(key), login.clone());
    let account = login.account;
    let issued = shared
        .store
        .call(move |store| {
            let holder = Holder::from(&login);
            tickets::issue(store, &key, holder, bound, when, resets.as_deref())
        })
        .await;
    match issued {
        Ok(Ok(ticket)) => {
            info!(account = %account, "login endpoint: ticket issued");
            Some(ticket)
        }
        _ => None,
    }
}

/// A login name trvd does not know. It is a sign-up by first login when sign-up takes one, the
/// name and the password fit the rules and the address has sign-ups left this hour. Else the 401
/// of an unknown name, counted as a failure.
async fn begin_sign_up(
    shared: &Arc<Shared>,
    web: &Web,
    client: IpAddr,
    login_name: &str,
    typed: &str,
) -> Response {
    let Some(key) = shared.auth.ticket_key.clone() else {
        return refused();
    };
    let rules = shared.sign_up_rules();
    let now = time::OffsetDateTime::now_utc();
    let may = shared
        .store
        .call(move |store| identity::may_begin_sign_up(store, rules, now))
        .await;
    let fits = libretrv_store::auth::is_login_name(login_name) && password::acceptable(typed);
    if !matches!(may, Ok(Ok(true))) || !fits || web.sign_ups.full(client, Instant::now()) {
        // The same work as a wrong password.
        web.verify(typed, None).await;
        web.failures.note(client, Instant::now());
        return refused();
    }
    web.sign_ups.note(client, Instant::now());
    let Some(hash) = web.hash(typed).await else {
        return refused();
    };
    let until = now.saturating_add(shared.auth.signup_window);
    let name = login_name.to_owned();
    let begun = shared
        .store
        .call(move |store| store.auth().begin_sign_up(&name, &hash, until))
        .await;
    match begun {
        Ok(Ok(login)) => {
            info!(account = %login.account, "login endpoint: a sign-up by first login began");
            issue(shared, &key, client, &login, None).await
        }
        _ => refused(),
    }
}

/// A password reset: when `login`'s account has a live setup code and `typed` fits the password
/// rules, a reset ticket carrying `typed`'s hash; the AS sets it once the code is typed in the
/// name box (`crate::signup`). `None` otherwise.
async fn reset(
    shared: &Arc<Shared>,
    web: &Web,
    client: IpAddr,
    login: &Login,
    typed: &str,
) -> Option<Response> {
    let key = shared.auth.ticket_key.clone()?;
    if !password::acceptable(typed) {
        return None;
    }
    let (account, now) = (login.account, time::OffsetDateTime::now_utc());
    let pending = shared
        .store
        .call(move |store| store.auth().has_setup_code(Some(account), now))
        .await;
    if !matches!(pending, Ok(Ok(true))) {
        return None;
    }
    let hash = web.hash(typed).await?;
    info!(account = %account, "login endpoint: a new password for a reset; it waits for the code");
    Some(issue(shared, &key, client, login, Some(hash)).await)
}

/// What a form did, for the page.
enum Outcome {
    Done(String),
    Refused(String),
}

impl Outcome {
    fn as_notice(&self) -> Notice<'_> {
        match self {
            Self::Done(text) => Notice::Done(text),
            Self::Refused(text) => Notice::Refused(text),
        }
    }
}

/// Why a form made no account.
#[derive(Debug, thiserror::Error)]
enum NotMade {
    #[error("sign-up is off: auth.mode is glyph")]
    Glyph,
    #[error("too many sign-ups from this address; try again in an hour")]
    TooMany,
    #[error(transparent)]
    Refused(#[from] SignUpError),
}

impl NotMade {
    fn status(&self) -> u16 {
        match self {
            Self::Glyph | Self::Refused(SignUpError::Failed) => 503,
            Self::TooMany => 429,
            Self::Refused(_) => 400,
        }
    }
}

/// Makes the account that `form` asks for, whose password was typed `again`.
async fn make_account(
    shared: &Arc<Shared>,
    web: &Web,
    client: IpAddr,
    form: &Form,
    again: &str,
) -> Result<SignedUp, NotMade> {
    if shared.auth.ticket_key.is_none() {
        return Err(NotMade::Glyph);
    }
    let now = Instant::now();
    if web.sign_ups.full(client, now) {
        return Err(NotMade::TooMany);
    }
    let (login, password) = (form.text("login"), form.text("password"));
    let checked = identity::read_sign_up(login, password, again, form.text("code"))?;
    web.sign_ups.note(client, now);
    let hash = web.hash(checked.password).await;
    let hash = hash.ok_or(SignUpError::Failed)?;
    let rules = shared.sign_up_rules();
    let (name, code) = (checked.login_name.to_owned(), checked.code);
    let made = shared
        .store
        .call(move |store| identity::finish_sign_up(store, rules, &name, code, &hash))
        .await
        .unwrap_or(Err(SignUpError::Failed))?;
    match made {
        SignedUp::Created { account, approved } => {
            info!(account = %account, approved, "sign-up: account made");
        }
        SignedUp::SetUp { account } => {
            info!(account = %account, "sign-up: a setup code set a login");
        }
    }
    Ok(made)
}

async fn sign_up(shared: &Arc<Shared>, web: &Web, client: IpAddr, form: &Form) -> (u16, Outcome) {
    match make_account(shared, web, client, form, form.text("password2")).await {
        Ok(SignedUp::Created { approved, .. }) => {
            let text = if approved {
                "Your account is made. Log in with it in the game's window."
            } else {
                "Your account is made and waits for the admin's approval; then log in with it in \
                 the game's window."
            };
            (200, Outcome::Done(text.into()))
        }
        Ok(SignedUp::SetUp { .. }) => {
            let text = "Your login is set. Log in with it in the game's window.";
            (200, Outcome::Done(text.into()))
        }
        Err(why) => (why.status(), Outcome::Refused(why.to_string())),
    }
}

async fn change_password(
    shared: &Arc<Shared>,
    web: &Web,
    client: IpAddr,
    form: &Form,
) -> (u16, Outcome) {
    let new = form.text("new_password");
    if !password::acceptable(new) {
        return (400, Outcome::Refused(SignUpError::Password.to_string()));
    }
    if new != form.text("new_password2") {
        return (400, Outcome::Refused(SignUpError::Mismatch.to_string()));
    }
    let checked = check(
        shared,
        web,
        client,
        form.text("login"),
        form.text("password"),
    )
    .await;
    let account = match checked {
        Some((Verdict::Accepted(login), _)) => login.account,
        Some((Verdict::NotAuthorized { account, .. }, _)) => account,
        _ => {
            let text =
                "the login name or the password is wrong, or the login is locked for a while";
            return (401, Outcome::Refused(text.into()));
        }
    };
    let Some(hash) = web.hash(new).await else {
        return (503, Outcome::Refused(SignUpError::Failed.to_string()));
    };
    let changed = shared
        .store
        .call(move |store| {
            store
                .auth()
                .set_password(libretrv_store::Actor::server(), account, &hash)
        })
        .await;
    match changed {
        Ok(Ok(revoked)) => {
            shared.registry.end_account(account, "its password changed");
            info!(account = %account, revoked, "password changed");
            let text = "Your password is changed; log in again with the new one.";
            (200, Outcome::Done(text.into()))
        }
        _ => (503, Outcome::Refused(SignUpError::Failed.to_string())),
    }
}
