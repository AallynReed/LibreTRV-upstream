//! trvd's HTTP API: JSON that anyone may read ([`public`]), and a signed-in player's own data
//! ([`me`]). It answers while trvd.yaml has it on (`api`).

mod me;
mod public;

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use libretrv_admin::http::{Method, Request, Response};
use libretrv_store::AccountId;
use libretrv_store::auth::digest;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::time::Instant;

use crate::config::ApiPart;
use crate::net::{PerAddress, Taken};
use crate::server::Shared;

const MINUTE: Duration = Duration::from_secs(60);

/// Public requests of an address in a minute.
const PUBLIC_PER_MINUTE: usize = 60;

/// Searches for players of an address in a minute, among its public requests.
const SEARCHES_PER_MINUTE: usize = 20;

/// Requests for one player's own data in a minute.
const OWN_PER_MINUTE: usize = 120;

/// Tokens that do not work an address may send in a minute.
const REFUSED_PER_MINUTE: usize = 30;

/// Requests worked on at once, and how long another waits for its turn.
const TURNS: usize = 8;
const TURN_WAIT: Duration = Duration::from_secs(2);

/// What the API's requests share.
pub(super) struct Api {
    public: PerAddress,
    searches: PerAddress,
    own: PerAddress<AccountId>,
    refused: PerAddress,
    turns: Semaphore,
    boards: tokio::sync::Mutex<public::Boards>,
}

impl Default for Api {
    fn default() -> Self {
        Self {
            public: PerAddress::new(MINUTE, PUBLIC_PER_MINUTE),
            searches: PerAddress::new(MINUTE, SEARCHES_PER_MINUTE),
            own: PerAddress::new(MINUTE, OWN_PER_MINUTE),
            refused: PerAddress::new(MINUTE, REFUSED_PER_MINUTE),
            turns: Semaphore::new(TURNS),
            boards: tokio::sync::Mutex::default(),
        }
    }
}

impl Shared {
    /// Whether `part` of the API answers while it is on.
    fn api_part_on(&self, part: ApiPart) -> bool {
        !self.auth.api.off.contains(&part)
    }
}

/// The API's answer to `request`; `None` for a path that is not its own.
pub(super) async fn route(
    shared: &Arc<Shared>,
    api: &Api,
    client: IpAddr,
    request: &Request,
) -> Option<Response> {
    let rest = request.path.strip_prefix("/api/v1/")?;
    if !shared.auth.api.enabled {
        return Some(error(404, "not_found", "this server's API is off"));
    }
    let answer = match request.method {
        Method::Options => preflight(),
        _ => answer(shared, api, client, request, rest).await,
    };
    let exposed = "ETag, RateLimit-Limit, RateLimit-Remaining, RateLimit-Reset, Retry-After, WWW-Authenticate";
    Some(super::for_any_site(answer).with_header("Access-Control-Expose-Headers", exposed))
}

fn preflight() -> Response {
    Response::new(204, "text/plain; charset=utf-8", "")
        .with_header("Access-Control-Allow-Methods", "GET, POST")
        .with_header(
            "Access-Control-Allow-Headers",
            "Authorization, Content-Type, If-None-Match",
        )
        .with_header("Access-Control-Max-Age", "600")
}

async fn answer(
    shared: &Arc<Shared>,
    api: &Api,
    client: IpAddr,
    request: &Request,
    rest: &str,
) -> Response {
    let Ok(Ok(_turn)) = tokio::time::timeout(TURN_WAIT, api.turns.acquire()).await else {
        return busy();
    };
    let parts: Vec<&str> = rest.split('/').collect();
    if request.method == Method::Post && parts != ["me", "privacy"] {
        return error(405, "method_not_allowed", "this address takes GET")
            .with_header("Allow", "GET");
    }
    if parts[0] == "me" {
        return me::answer(shared, api, client, request, &parts[1..]).await;
    }
    let taken = api.public.take(client, Instant::now());
    if !taken.passed {
        return past(taken);
    }
    public::answer(shared, api, client, request, &parts).await
}

fn error(status: u16, code: &str, message: &str) -> Response {
    Response::json(status, &json!({"error": code, "message": message}))
}

fn not_found() -> Response {
    error(404, "not_found", "there is nothing here")
}

fn part_off() -> Response {
    error(404, "off", "this server has this part of its API off")
}

fn too_many() -> Response {
    error(429, "too_many_requests", "too many requests; wait a minute")
        .with_header("Retry-After", "60")
}

/// The refusal of a request past the limit that `taken` tells of.
fn past(taken: Taken) -> Response {
    let wait = seconds(taken.next);
    let why = format!("too many requests; wait {wait} seconds");
    told(
        error(429, "too_many_requests", &why).with_header("Retry-After", wait.to_string()),
        taken,
    )
}

/// `answer` with how its player stands against the limit.
fn told(answer: Response, taken: Taken) -> Response {
    answer
        .with_header("RateLimit-Limit", taken.max.to_string())
        .with_header("RateLimit-Remaining", taken.left.to_string())
        .with_header("RateLimit-Reset", seconds(taken.next).to_string())
}

/// `wait` in whole seconds, never too few.
fn seconds(wait: Duration) -> u64 {
    wait.as_millis()
        .div_ceil(1000)
        .try_into()
        .unwrap_or(u64::MAX)
}

fn busy() -> Response {
    error(503, "unavailable", "the server is busy; try again soon").with_header("Retry-After", "5")
}

/// `value` for a minute's keeping, or that what `request` holds is still right.
fn kept(request: &Request, value: &Value) -> Response {
    let body = value.to_string();
    let tag = format!("\"{}\"", hex::encode(&digest(&body)[..16]));
    let same = request.header("if-none-match").is_some_and(|tags| {
        tags.split(',')
            .any(|held| held.trim().trim_start_matches("W/") == tag)
    });
    let answer = if same {
        Response::new(304, "application/json", "")
    } else {
        Response::new(200, "application/json", body)
    };
    answer.kept_a_minute().with_header("ETag", tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_held_is_not_sent_again() {
        let mut request = Request {
            method: Method::Get,
            path: "/api/v1/status".into(),
            query: None,
            headers: Vec::new(),
            body: Vec::new(),
        };
        let first = kept(&request, &json!({"a": 1}));
        assert_eq!(first.status, 200);
        let tag = &first
            .headers
            .iter()
            .find(|(name, _)| *name == "ETag")
            .unwrap()
            .1;
        request
            .headers
            .push(("if-none-match".into(), format!("\"x\", W/{tag}")));
        let again = kept(&request, &json!({"a": 1}));
        assert_eq!((again.status, again.body.len()), (304, 0));
        assert_eq!(kept(&request, &json!({"a": 2})).status, 200);
    }
}
