//! A signed-in player's own data, for the token of its kept sign-in (`crate::web::launcher`).

use std::net::IpAddr;
use std::sync::Arc;

use libretrv_admin::http::{Method, Request, Response};
use libretrv_admin::{AdminError, CollectionKindName, Timestamp};
use libretrv_content::tables::player_metric;
use libretrv_store::{AccountId, Shows};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{Api, busy, error, not_found, part_off, past, told, too_many};
use crate::admin::{Backend, metrics_named};
use crate::config::ApiPart;
use crate::identity::Verdict;
use crate::server::Shared;
use crate::web::form::Form;
use crate::web::launcher;
use crate::world::host::rank_name;

/// What a player reads of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Own {
    Profile,
    Inventory,
    Currencies,
    Playtime,
    Claims,
    Collections,
    Stats,
    Clubs,
    Privacy,
}

impl Own {
    fn of(parts: &[&str]) -> Option<Self> {
        Some(match parts {
            [] => Self::Profile,
            ["inventory"] => Self::Inventory,
            ["currencies"] => Self::Currencies,
            ["playtime"] => Self::Playtime,
            ["claims"] => Self::Claims,
            ["collections"] => Self::Collections,
            ["stats"] => Self::Stats,
            ["clubs"] => Self::Clubs,
            ["privacy"] => Self::Privacy,
            _ => return None,
        })
    }
}

/// The answer to `/api/v1/me` and `parts`.
pub(super) async fn answer(
    shared: &Arc<Shared>,
    api: &Api,
    client: IpAddr,
    request: &Request,
    parts: &[&str],
) -> Response {
    let Some(own) = Own::of(parts) else {
        return not_found();
    };
    if !shared.api_part_on(ApiPart::Me) {
        return part_off();
    }
    let token = request.header("authorization").and_then(|value| {
        let (scheme, token) = value.split_once(' ')?;
        scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
    });
    let Some(token) = token else {
        return error(401, "unauthorized", "this needs a player's token")
            .with_header("WWW-Authenticate", "Bearer");
    };
    if api.refused.full(client, Instant::now()) {
        return too_many();
    }
    let account = match launcher::kept(shared, token).await {
        Some(Verdict::Accepted(login)) => login.account,
        Some(_) => {
            api.refused.note(client, Instant::now());
            let why = "this token does not work, or no longer";
            return error(401, "invalid_token", why)
                .with_header("WWW-Authenticate", "Bearer error=\"invalid_token\"");
        }
        None => return busy(),
    };
    let taken = api.own.take(account, Instant::now());
    if !taken.passed {
        return past(taken);
    }
    told(given(shared, request, own, account).await, taken)
}

async fn given(shared: &Arc<Shared>, request: &Request, own: Own, account: AccountId) -> Response {
    if request.method == Method::Post {
        let form = Form::parse(&request.body);
        let shows = Shows {
            profile: form.text("public_profile") == "1",
            off_boards: form.text("off_boards") == "1",
        };
        let backend = Backend::new(Arc::clone(shared));
        let kept = backend.store(move |store| Ok(store.visibility().choose(account, shows)?));
        if kept.await.is_err() {
            return busy();
        }
    }
    let query = Form::parse(request.query.as_deref().unwrap_or_default().as_bytes());
    let kind = match query.get("kind").filter(|_| own == Own::Collections) {
        None => None,
        Some(kind) => match kind.parse::<CollectionKindName>() {
            Ok(kind) => Some(kind),
            Err(why) => return error(400, "bad_request", &why.to_string()),
        },
    };
    match read(shared, account, own, kind).await {
        Ok(value) => Response::json(200, &value),
        Err(_) => busy(),
    }
}

async fn read(
    shared: &Arc<Shared>,
    id: AccountId,
    own: Own,
    kind: Option<CollectionKindName>,
) -> Result<Value, AdminError> {
    let backend = Backend::new(Arc::clone(shared));
    match own {
        Own::Profile => {
            let read = backend.for_account(id, move |store, host| {
                let Some(account) = store.accounts().get(id)? else {
                    return Ok(Value::Null);
                };
                let name = account.display_name.as_deref();
                let mut player = host.api_player(store, id, name)?;
                let time = |at: time::OffsetDateTime| {
                    Timestamp::from_unix_seconds(at.unix_timestamp()).map(|at| at.to_string())
                };
                player["member_since"] = json!(time(account.created_at));
                player["last_login_at"] = json!(account.last_login.and_then(time));
                Ok(player)
            });
            read.await
        }
        Own::Inventory => {
            let read = backend.for_account(id, move |store, host| Ok(host.api_items(store, id)?));
            Ok(json!({"items": read.await?}))
        }
        Own::Currencies => {
            let read = backend.for_account(id, move |store, _| {
                let wallet = store.wallets().get(id)?;
                Ok(json!({"credits": wallet.credits, "cubits": wallet.cubits}))
            });
            read.await
        }
        Own::Playtime | Own::Stats => {
            let read = backend.for_account(id, move |store, host| {
                host.write_tallies(store, Some(id));
                Ok(store.metrics().load(id)?)
            });
            let counters = read.await?;
            if own == Own::Stats {
                return Ok(json!({"stats": metrics_named(counters)}));
            }
            let seconds = player_metric("SecondsLoggedIn");
            let played = counters.iter().find(|(metric, _)| Some(*metric) == seconds);
            Ok(json!({"seconds": played.map_or(0, |(_, seconds)| *seconds)}))
        }
        Own::Claims => {
            let read = backend.for_account(id, move |store, host| Ok(host.api_claims(store, id)?));
            Ok(json!({"claims": read.await?}))
        }
        Own::Collections => {
            let read = backend.for_account(id, move |store, host| {
                Ok(host.api_collections(store, id, kind)?)
            });
            read.await
        }
        Own::Clubs => {
            let read = backend.store(move |store| {
                let mut clubs = Vec::new();
                for member in store.clubs().clubs_of(id)? {
                    let invited = libretrv_world::clubs::Rank::INVITED.get();
                    if member.rank > invited
                        && let Some(club) = store.clubs().get(member.club)?
                    {
                        clubs.push(json!({
                            "id": club.id.0,
                            "name": club.name,
                            "rank": rank_name(member.rank),
                        }));
                    }
                }
                Ok(clubs)
            });
            Ok(json!({"clubs": read.await?}))
        }
        Own::Privacy => {
            let read = backend.store(move |store| {
                let shows = store.visibility().shows(id)?;
                Ok(json!({"public_profile": shows.profile, "off_boards": shows.off_boards}))
            });
            read.await
        }
    }
}
