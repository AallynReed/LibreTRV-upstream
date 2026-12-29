//! trvd's HTTP API as a dashboard and the launcher use it: the public addresses, a player's sign-in and its own data.

mod support;

use libretrv_admin::{DenyParams, Request};
use libretrv_client::TestIdentity;
use libretrv_store::auth::{Admission, SignUp};
use libretrv_store::{AccountId, Actor, Store};
use libretrvd::config::ApiPart;
use serde_json::{Value, json};
use support::e2e::{config_for, login_with};
use support::web::{Answer, get, post, send};
use support::*;

/// "Newbie", account 1, whose login name is another; and account 2, which has no name yet.
fn prepare(store: &mut Store) {
    use argon2::PasswordHasher;

    let hash = argon2::Argon2::default()
        .hash_password_with_salt(b"old horse 1", &[7; 16])
        .unwrap()
        .to_string();
    for login_name in ["zqlogin", "zqnameless"] {
        let sign_up = SignUp {
            login_name,
            password_hash: &hash,
            code: None,
            admission: Admission {
                open: true,
                invites: true,
                approval: false,
            },
        };
        let made = store.auth().sign_up(Actor::server(), &sign_up).unwrap();
        if login_name == "zqlogin" {
            let named = store
                .accounts()
                .choose_name(Actor::server(), made.account(), "Newbie");
            named.unwrap().unwrap();
        }
    }
}

/// [`prepare`], with account 1's profile public.
fn prepare_public(store: &mut Store) {
    prepare(store);
    let shows = libretrv_store::Shows {
        profile: true,
        off_boards: false,
    };
    let one = AccountId(1);
    store.visibility().choose(one, shows).unwrap();
}

/// [`prepare_public`], with a club of account 1 and a vault club.
fn prepare_clubs(store: &mut Store) {
    prepare_public(store);
    for (kind, name) in ["Zq Crew", "Zq Vault"].into_iter().enumerate() {
        let club = libretrv_store::NewClub {
            name: name.to_owned(),
            kind: u8::try_from(kind).unwrap(),
            creator: AccountId(1),
            primary: kind == 0,
            position: i64::try_from(kind).unwrap(),
            joined_at: 1_000,
            template: 2,
        };
        store.clubs().create(Actor::server(), &club).unwrap();
    }
}

/// A server with the API on but for `off`; without it for `None`.
async fn server(off: Option<&[ApiPart]>) -> Harness {
    let auth = libretrvd::AuthSettings::libre(&[9; libretrv_codec::SIGNING_KEY_LEN]);
    let auth = match off {
        Some(off) => auth.with_api(off),
        None => auth,
    };
    Harness::start_with(Options {
        auth: Some(auth),
        prepare: Some(Box::new(prepare_clubs)),
        ..Options::default()
    })
    .await
}

fn json(answer: &Answer) -> Value {
    serde_json::from_str(&answer.body).unwrap_or_else(|_| panic!("{}", answer.body))
}

const RIGHT: &str = "username=zqlogin&password=old+horse+1";

async fn sign_in(harness: &Harness) -> String {
    let form = format!("{RIGHT}&keep=1");
    let answer = post(harness.auth_addr(), "/launcher/signin", &form).await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    json(&answer)["token"].as_str().unwrap().to_owned()
}

async fn mine(harness: &Harness, token: &str, path: &str, set: Option<&str>) -> Answer {
    let bearer = format!("Bearer {token}");
    let headers = [("Authorization", bearer.as_str())];
    let method = if set.is_some() { "POST" } else { "GET" };
    let path = format!("/api/v1/me{path}");
    send(
        harness.auth_addr(),
        method,
        &path,
        &headers,
        set.unwrap_or_default(),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_answers_only_when_on() {
    let harness = server(None).await;
    for path in ["status", "me", "boards"] {
        let answer = get(harness.auth_addr(), &format!("/api/v1/{path}")).await;
        assert_eq!(answer.status, 404, "{path}");
    }
    let harness = server(Some(&[ApiPart::Boards, ApiPart::Me])).await;
    for (path, status) in [
        ("status", 200),
        ("players/Newbie", 200),
        ("players/Newbie/boards", 404),
        ("boards", 404),
        ("me", 404),
    ] {
        let answer = get(harness.auth_addr(), &format!("/api/v1/{path}")).await;
        assert_eq!(answer.status, status, "{path}");
        assert!(status == 200 || json(&answer)["error"] == "off", "{path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anyone_reads_what_players_see_of_each_other() {
    let harness = server(Some(&[])).await;
    let endpoint = harness.auth_addr();

    let answer = get(endpoint, "/api/v1/status").await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.header("access-control-allow-origin"), Some("*"));
    assert_eq!(answer.header("cache-control"), Some("public, max-age=60"));
    assert_eq!(json(&answer)["players_online"], 0);
    let tag = [("If-None-Match", answer.header("etag").unwrap())];
    let again = send(endpoint, "GET", "/api/v1/status", &tag, "").await;
    assert_eq!((again.status, again.body.as_str()), (304, ""));

    let player = get(endpoint, "/api/v1/players/nEwbie").await;
    assert_eq!(player.status, 200, "{}", player.body);
    assert!(!player.body.contains("zqlogin"), "{}", player.body);
    let player = json(&player);
    assert_eq!(
        (&player["id"], &player["name"]),
        (&json!(1), &json!("Newbie"))
    );
    assert_eq!(player["mastery"]["trv"], 1);
    assert_eq!(
        json(&get(endpoint, "/api/v1/players/by-id/1").await),
        player
    );

    let clubs = json(&get(endpoint, "/api/v1/clubs?name=ZQ").await);
    assert_eq!(clubs["total"], 1, "a vault club is not listed: {clubs}");
    let club = format!("/api/v1/clubs/{}", clubs["items"][0]["id"]);
    let club = json(&get(endpoint, &club).await);
    let newbie = json!([{"id": 1, "name": "Newbie", "rank": "President"}]);
    assert_eq!(club["public_members"], newbie);

    for (path, status) in [
        ("players/zqlogin", 404),
        ("players/by-id/2", 404),
        ("players/by-id/x", 404),
        ("players/%ff", 404),
        ("boards/999999", 404),
        ("clubs/999", 404),
        ("winners/1", 404),
        ("nothing", 404),
        ("", 404),
        ("players?name=ne", 400),
        ("events?days=0", 400),
        ("market?page=0", 400),
    ] {
        let answer = get(endpoint, &format!("/api/v1/{path}")).await;
        assert_eq!(answer.status, status, "{path}");
        assert!(json(&answer)["error"].is_string(), "{path}");
    }
    for (path, field) in [
        ("boards", "boards"),
        ("market?name=zq&item=zq", "items"),
        ("winners", "contests"),
        ("events?days=500", "items"),
        ("players?name=new", "items"),
        ("players/Newbie/boards", "places"),
    ] {
        let answer = json(&get(endpoint, &format!("/api/v1/{path}")).await);
        assert!(answer[field].is_array(), "{path}: {answer}");
    }
    let answer = post(endpoint, "/api/v1/status", "").await;
    assert_eq!((answer.status, answer.header("allow")), (405, Some("GET")));
    let asked = send(endpoint, "OPTIONS", "/api/v1/me", &[], "").await;
    let allowed = asked.header("access-control-allow-headers").unwrap();
    assert!(asked.status == 204 && allowed.contains("Authorization"));

    let mut last = get(endpoint, "/api/v1/status").await;
    for _ in 0..60 {
        last = get(endpoint, "/api/v1/status").await;
    }
    assert_eq!(last.status, 429);
    let wait: u64 = last.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=60).contains(&wait), "{wait}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_player_reads_its_own_data_and_hides_its_profile() {
    let harness = server(Some(&[])).await;
    let endpoint = harness.auth_addr();
    let token = sign_in(&harness).await;

    let me = mine(&harness, &token, "", None).await;
    assert_eq!(
        (me.status, me.header("cache-control")),
        (200, Some("no-store"))
    );
    assert_eq!(me.header("ratelimit-remaining"), Some("119"));
    assert!(!me.body.contains("zqlogin"), "{}", me.body);
    assert_eq!(json(&me)["name"], "Newbie");
    for (path, field) in [
        ("inventory", "items"),
        ("currencies", "credits"),
        ("playtime", "seconds"),
        ("claims", "claims"),
        ("collections", "titles"),
        ("collections?kind=mount", "kinds"),
        ("stats", "stats"),
        ("clubs", "clubs"),
    ] {
        let answer = mine(&harness, &token, &format!("/{path}"), None).await;
        assert_eq!(answer.status, 200, "{path}: {}", answer.body);
        assert!(
            json(&answer).get(field).is_some(),
            "{path}: {}",
            answer.body
        );
    }
    let wrong = mine(&harness, &token, "/collections?kind=zq", None).await;
    assert_eq!(wrong.status, 400);

    let shown = json!({"public_profile": true, "off_boards": false});
    assert_eq!(json(&mine(&harness, &token, "/privacy", None).await), shown);
    let hidden = mine(&harness, &token, "/privacy", Some("off_boards=1")).await;
    let expected = json!({"public_profile": false, "off_boards": true});
    assert_eq!(json(&hidden), expected);
    let nobody = get(endpoint, "/api/v1/players/ZqNobody").await;
    for path in ["Newbie", "by-id/1", "Newbie/boards"] {
        let answer = get(endpoint, &format!("/api/v1/players/{path}")).await;
        assert_eq!((answer.status, &answer.body), (404, &nobody.body), "{path}");
    }
    let refused = mine(&harness, &token, "", Some("x=1")).await;
    assert_eq!(refused.status, 405);

    let bare = get(endpoint, "/api/v1/me").await;
    assert_eq!(
        (bare.status, bare.header("www-authenticate")),
        (401, Some("Bearer"))
    );
    assert_eq!(mine(&harness, &"0".repeat(64), "", None).await.status, 401);
    let mut store = Store::open(&harness.db_path).unwrap();
    store
        .accounts()
        .deny(Actor::server(), AccountId(1))
        .unwrap();
    assert_eq!(mine(&harness, &token, "", None).await.status, 401);
}

/// The launcher's sign-in gives the game's ticket, and a kept one gives more until the player signs out or its
/// password changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launcher_signs_in_and_keeps_it() {
    let harness = server(None).await;
    let endpoint = harness.auth_addr();
    assert_eq!(get(endpoint, "/launcher.json").await.status, 404);

    let answer = post(endpoint, "/launcher/signin", RIGHT).await;
    let body = json(&answer);
    assert_eq!(
        (&body["name"], &body["shown"], &body["token"]),
        (&json!("zqlogin"), &json!("Newbie"), &Value::Null)
    );
    let ticket = body["ticket"].as_str().unwrap();
    let config = config_for(TestIdentity::issued(ticket).unwrap());
    drop(login_with(harness.as_addr(), config).await);
    let wrong = "username=zqlogin&password=wrong+horse&keep=1";
    assert_eq!(post(endpoint, "/launcher/signin", wrong).await.status, 401);

    let resume = async |token: &str| {
        let form = format!("token={token}");
        post(endpoint, "/launcher/resume", &form).await
    };
    let kept = sign_in(&harness).await;
    for _ in 0..2 {
        let again = resume(&kept).await;
        assert!(again.status == 200 && json(&again)["ticket"].is_string());
    }
    for none in ["", &"0".repeat(64)] {
        let ended = resume(none).await;
        assert_eq!(
            (ended.status, ended.header("x-libretrv-ended")),
            (401, Some("1"))
        );
    }
    let out = post(endpoint, "/launcher/signout", &format!("token={kept}")).await;
    assert_eq!((out.status, resume(&kept).await.status), (200, 401));

    let kept = sign_in(&harness).await;
    let mut store = Store::open(&harness.db_path).unwrap();
    // A kept sign-in types no password: the wrong ones still count.
    let failures = |store: &mut Store| store.auth().login("zqlogin").unwrap().unwrap().failures;
    assert_eq!(failures(&mut store), 0);
    assert_eq!(post(endpoint, "/launcher/signin", wrong).await.status, 401);
    assert_eq!(resume(&kept).await.status, 200);
    assert_eq!(failures(&mut store), 1);
    let hash = store
        .auth()
        .login("zqlogin")
        .unwrap()
        .unwrap()
        .password_hash;
    (store
        .auth()
        .set_password(Actor::server(), AccountId(1), &hash))
    .unwrap();
    assert_eq!(resume(&kept).await.status, 401);
}

/// Whom a sign-in lets play is for the launcher and the server's own sites: another site's page
/// isn't given it. Tokens are tried a few times a minute, and an address ban holds behind a proxy
/// for the address behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sign_ins_are_for_the_launcher_and_own_sites() {
    const OWN: &str = "https://dashboard.example.org";
    let auth = libretrvd::AuthSettings::libre(&[9; libretrv_codec::SIGNING_KEY_LEN]);
    let harness = Harness::start_with(Options {
        auth: Some(auth.with_site(OWN).behind("127.0.0.0/8".parse().unwrap())),
        prepare: Some(Box::new(prepare)),
        ..Options::default()
    })
    .await;
    let endpoint = harness.auth_addr();
    let ask = async |path: &str, header: (&str, &str), body: &str| {
        send(endpoint, "POST", path, &[header], body).await
    };
    for (origin, read_by) in [(OWN, Some(OWN)), ("https://other.example.org", None)] {
        let answer = ask("/launcher/signin", ("Origin", origin), RIGHT).await;
        let allowed = answer.header("access-control-allow-origin");
        assert_eq!((answer.status, allowed), (200, read_by), "{origin}");
    }

    let form = format!("token={}", "0".repeat(64));
    let from = |ip| ("X-Forwarded-For", ip);
    for _ in 0..30 {
        let answer = ask("/launcher/resume", from("203.0.113.5"), &form).await;
        assert_eq!(answer.status, 401);
    }
    let answer = ask("/launcher/signout", from("203.0.113.5"), &form).await;
    assert_eq!(
        (answer.status, answer.header("retry-after")),
        (429, Some("60"))
    );
    let answer = ask("/launcher/resume", from("203.0.113.6"), &form).await;
    assert_eq!(answer.status, 401, "another player's address");

    let deny = Request::AccessDeny(DenyParams {
        account: None,
        network: Some("203.0.113.6".to_owned()),
        reason: "spam".to_owned(),
        minutes: None,
    });
    harness.admin().await.call(&deny).await.unwrap();
    assert!(refuses(endpoint, "203.0.113.6").await);
    assert!(!refuses(endpoint, "203.0.113.5").await);
}

/// Whether the endpoint hangs up on `ip` behind the proxy without an answer.
async fn refuses(endpoint: std::net::SocketAddr, ip: &str) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(endpoint).await.unwrap();
    let request = format!("GET / HTTP/1.1\r\nHost: x\r\nX-Forwarded-For: {ip}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    answer.is_empty()
}
