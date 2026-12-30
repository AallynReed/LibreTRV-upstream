//! What the LibreTRV launcher asks trvd: the server's details (`/launcher.json`), a new account and
//! a player's sign-in, whose ticket it hands to the game. A kept sign-in gives a token, which signs in again
//! and reads the player's own data (`crate::web::api`); trvd keeps the token's digest alone.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use libretrv_admin::http::Response;
use libretrv_store::StoreError;
use libretrv_store::auth::{AuthRefusal, Login, SignedUp, digest};
use serde::Serialize;
use serde_json::json;
use time::OffsetDateTime;
use tracing::info;
use zeroize::Zeroizing;

use super::form::Form;
use super::{NotMade, Web, check, make_account, make_ticket};
use crate::config::{AuthMode, ClientConfig, Config, KeyExchangeMode, SignupMode};
use crate::identity::{SignUpError, SignUpRules, Verdict, kit};
use crate::server::Shared;
use crate::token::fill_random;

/// What `/launcher.json` says for as long as trvd runs.
#[derive(Clone, Debug, Serialize)]
pub struct Details {
    name: String,
    login: String,
    game: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    public_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<String>,
    #[serde(flatten)]
    client: Option<ClientConfig>,
    build: String,
}

impl Details {
    /// The details of `config`, playing `build`; `None` when the launcher has no way in: logins
    /// left to Glyph, or no public address of the login endpoint.
    pub(crate) fn of(config: &Config, build: &str) -> Option<Self> {
        if config.auth.mode != AuthMode::Libre {
            return None;
        }
        let (login, game) = kit::addresses(config).ok()?;
        let key = config.auth.secrets_dir.join(kit::KX_PUBLIC_FILE);
        let exchange = config.auth.key_exchange != KeyExchangeMode::Off;
        let mut client = config.launcher.client.clone();
        if let Some(served) = client.as_mut().filter(|client| client.folder.is_some()) {
            served.files = Some(format!("{login}/client"));
        }
        Some(Self {
            name: config.launcher.name.clone(),
            login,
            game,
            public_key: exchange
                .then(|| std::fs::read_to_string(key).ok())
                .flatten(),
            files: config.launcher.files.clone(),
            client,
            build: build.to_owned(),
        })
    }
}

impl Details {
    /// These details with what an admin may switch while trvd runs.
    fn said(&self, api: bool, rules: SignUpRules) -> serde_json::Result<serde_json::Value> {
        let mut answer = serde_json::to_value(self)?;
        if api {
            answer["api"] = self.login.as_str().into();
        }
        if rules.mode != SignupMode::Off {
            answer["make_account"] = rules.mode_word().into();
        }
        Ok(answer)
    }

    /// The folder of the client that trvd serves itself.
    pub(super) fn client_folder(&self) -> Option<&Path> {
        self.client.as_ref()?.folder.as_deref()
    }
}

/// `GET /launcher.json`.
pub(super) fn details(shared: &Shared) -> Response {
    let Some(details) = &shared.launcher else {
        return Response::text(404, "this server has no launcher");
    };
    match details.said(shared.auth.api.enabled, shared.sign_up_rules()) {
        Ok(answer) => Response::json(200, &answer),
        Err(_) => failed(),
    }
}

const TURNED_OFF: &str = "This account is turned off; ask your admin.";

const REFUSED: &str = "That login name and password do not match, or the login is locked for 15 \
     minutes after too many tries.";

fn failed() -> Response {
    Response::text(503, "the server failed; try again later")
}

pub(super) fn too_many() -> Response {
    Response::text(429, "Too many tries; wait a minute and try again.")
        .with_header("Retry-After", "60")
}

/// The header of a refusal that ends a kept sign-in, which an answer from something in between lacks.
const ENDED: &str = "X-LibreTRV-Ended";

/// `POST /launcher/signin`: `username` and `password`, and `keep=1` for a token.
pub(super) async fn sign_in(
    shared: &Arc<Shared>,
    web: &Web,
    client: IpAddr,
    form: &Form,
) -> Response {
    let (name, typed) = (form.text("username").trim(), form.text("password"));
    let login = match check(shared, web, client, name, typed).await {
        Some((Verdict::Accepted(login), _)) => login,
        Some((Verdict::NotAuthorized { .. }, _)) => return Response::text(403, TURNED_OFF),
        Some(_) => return Response::text(401, REFUSED),
        None if web.failures.full(client, tokio::time::Instant::now()) => {
            return Response::text(
                429,
                "Too many wrong passwords; wait a minute and try again.",
            );
        }
        None => return failed(),
    };
    let token = if form.text("keep") == "1" && !login.is_provisional() {
        match keep(shared, &login).await {
            Some(token) => Some(token),
            None => return failed(),
        }
    } else {
        None
    };
    info!(account = %login.account, kept = token.is_some(), "launcher: signed in");
    answer(shared, client, &login, token).await
}

/// `POST /launcher/register`: a `login`, a `password` and the `code` of an invite where sign-up
/// takes one. The game asks for the in-game name.
pub(super) async fn register(
    shared: &Arc<Shared>,
    web: &Web,
    client: IpAddr,
    form: &Form,
) -> Response {
    let why = match make_account(shared, web, client, form, form.text("password")).await {
        Ok(made) => {
            let waits = matches!(made, SignedUp::Created { approved, .. } if !approved);
            return Response::json(200, &json!({ "waits": waits }));
        }
        Err(why) => why,
    };
    // The words are the launcher's, which says them in the player's language.
    let (field, word) = match &why {
        NotMade::Refused(SignUpError::Name) => (Some("login"), Some("username-rule")),
        NotMade::Refused(SignUpError::Password | SignUpError::Mismatch) => {
            (Some("password"), Some("password-length"))
        }
        NotMade::Refused(SignUpError::Refused(AuthRefusal::NameTaken)) => {
            (Some("login"), Some("username-taken"))
        }
        NotMade::Refused(
            SignUpError::CodeForm | SignUpError::Refused(AuthRefusal::CodeRefused),
        ) => (Some("code"), Some("wrong-code")),
        NotMade::Refused(SignUpError::Refused(_)) => (Some("code"), None),
        NotMade::Refused(SignUpError::Failed) | NotMade::Glyph | NotMade::TooMany => (None, None),
    };
    let told = why.to_string();
    let told = told[..1].to_uppercase() + &told[1..] + ".";
    Response::json(
        why.status(),
        &json!({ "field": field, "why": word, "error": told }),
    )
}

/// `POST /launcher/resume`: the `token` of a kept sign-in.
pub(super) async fn resume(shared: &Arc<Shared>, client: IpAddr, form: &Form) -> Response {
    match kept(shared, form.text("token")).await {
        Some(Verdict::Accepted(login)) => {
            info!(account = %login.account, "launcher: a kept sign-in used");
            answer(shared, client, &login, None).await
        }
        Some(Verdict::NotAuthorized { .. }) => {
            Response::text(403, TURNED_OFF).with_header(ENDED, "1")
        }
        Some(_) => Response::text(401, "Sign in again.").with_header(ENDED, "1"),
        None => failed(),
    }
}

/// Whom the `token` of a kept sign-in still signs in; `None` when trvd failed.
pub(super) async fn kept(shared: &Arc<Shared>, token: &str) -> Option<Verdict> {
    let (token, now) = (digest(token), OffsetDateTime::now_utc());
    shared
        .store
        .call(move |store| -> Result<Verdict, StoreError> {
            let Some(account) = store.auth().kept_sign_in(&token, now)? else {
                return Ok(Verdict::Refused);
            };
            // Not `identity::conclude`: no password was typed, so the wrong ones still count.
            Ok(match store.auth().login_of(account)? {
                Some(login) if login.allowed => Verdict::Accepted(login),
                Some(login) => Verdict::NotAuthorized {
                    account: login.account,
                    reason: "denied",
                },
                None => Verdict::Refused,
            })
        })
        .await
        .ok()?
        .ok()
}

/// `POST /launcher/signout`: forgets the `token` of a kept sign-in.
pub(super) async fn sign_out(shared: &Arc<Shared>, form: &Form) -> Response {
    let token = digest(form.text("token"));
    let ended = shared
        .store
        .call(move |store| store.auth().end_kept_sign_in(&token))
        .await;
    match ended {
        Ok(Ok(())) => Response::text(200, "signed out"),
        _ => failed(),
    }
}

/// Keeps a sign-in of `login`; its token.
async fn keep(shared: &Arc<Shared>, login: &Login) -> Option<Zeroizing<String>> {
    let mut token = Zeroizing::new([0u8; 32]);
    fill_random(token.as_mut()).ok()?;
    let token = Zeroizing::new(hex::encode(token.as_ref()));
    let (account, hash, now) = (login.account, digest(&token), OffsetDateTime::now_utc());
    let kept = shared
        .store
        .call(move |store| store.auth().keep_sign_in(account, &hash, now))
        .await;
    matches!(kept, Ok(Ok(()))).then_some(token)
}

async fn answer(
    shared: &Arc<Shared>,
    client: IpAddr,
    login: &Login,
    token: Option<Zeroizing<String>>,
) -> Response {
    let Some(key) = shared.auth.ticket_key.clone() else {
        return Response::text(503, "auth.mode is glyph");
    };
    let Some(ticket) = make_ticket(shared, &key, client, login, None).await else {
        return failed();
    };
    let account = login.account;
    let Ok(Ok(player)) = shared
        .store
        .call(move |store| store.accounts().get(account))
        .await
    else {
        return failed();
    };
    let ticket = ticket.text();
    let mut answer = json!({ "name": login.login_name, "ticket": ticket.expose().as_str() });
    if let Some(shown) = player.and_then(|player| player.display_name) {
        answer["shown"] = shown.into();
    }
    if let Some(token) = token {
        answer["token"] = token.as_str().into();
    }
    Response::json(200, &answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn details(rest: &str) -> Option<serde_json::Value> {
        let text = format!(
            "install:\n  path: /nonexistent\nlisten:\n  as: [127.0.0.1:6560]\n  world: [127.0.0.1]\n\
             world:\n  public_world_address: play.example.org\n{rest}"
        );
        let config: Config = serde_norway::from_str(&text).unwrap();
        Details::of(&config, "B").map(|details| serde_json::to_value(details).unwrap())
    }

    #[test]
    fn details_name_the_addresses_and_the_files() {
        let auth = "auth:\n  public_url: https://login.example.org\n";
        let whole = json!({
            "name": "Example", "login": "https://login.example.org",
            "game": "play.example.org:6560", "build": "B", "files": "https://files.example.org",
        });
        let launcher = "launcher:\n  name: Example\n  files: https://files.example.org\n";
        assert_eq!(details(&format!("{auth}{launcher}")), Some(whole));
        assert_eq!(details(auth).unwrap()["name"], "LibreTRV");
        let client = "launcher:\n  client:\n    program: opentrv.exe\n";
        let named = details(&format!("{auth}{client}")).unwrap();
        assert_eq!(named["client"], "opentrv.exe");
        assert_eq!(named.get("client_files"), None);
        let key = "0123456789abcdef".repeat(4);
        let served = format!("    files: https://files.example.org/opentrv\n    key: {key}\n");
        let served = details(&format!("{auth}{client}{served}")).unwrap();
        let files = json!("https://files.example.org/opentrv");
        assert_eq!(
            (&served["client_files"], &served["client_key"]),
            (&files, &json!(key))
        );
        let own = format!("{auth}{client}    folder: /srv/client\n    key: {key}\n");
        let own = details(&own).unwrap();
        assert_eq!(own["client_files"], "https://login.example.org/client");
        assert!(!own.to_string().contains("/srv/"), "{own}");
        assert_eq!(details(""), None, "no public address");
        assert_eq!(details(&format!("{auth}  mode: glyph\n")), None);
    }

    #[test]
    fn details_say_whether_an_account_can_be_made() {
        let said = |mode| {
            let details = Details {
                name: "Example".into(),
                login: "https://login.example.org".into(),
                game: "play.example.org:6560".into(),
                public_key: None,
                files: None,
                client: None,
                build: "B".into(),
            };
            let approval = false;
            let said = details.said(false, SignUpRules { mode, approval });
            said.unwrap()["make_account"].clone()
        };
        assert_eq!(said(SignupMode::Open), "open");
        assert_eq!(said(SignupMode::Invite), "invite");
        assert!(said(SignupMode::Off).is_null());
    }
}
