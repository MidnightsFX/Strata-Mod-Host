//! Signing Strata in to push modpacks. Strata opens `/strata/authorize/` in the browser; once the person signs in and
//! approves, the page hands Strata a one-time code through a `strata://auth` link (or to paste), and Strata trades it
//! at `POST /api/v2/auth/token` for an API token that pushes modpacks and likes packages but cannot publish packages.
//! Strata sends sha256 of a secret of its own with the request and the secret with the code (PKCE), so a code read off
//! the screen or a link is useless to anyone else.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use maud::html;
use serde::Deserialize;
use serde_json::json;
use tracing::info;

use crate::auth::{MaybeViewer, check_form, csrf_field, effective_state, hash_secret, random_secret, require};
use crate::db::{self, TokenScope, UserState};
use crate::index::sha256_hex;
use crate::modpacks::is_sha256;
use crate::pages;
use crate::publish::TOKEN_PREFIX;
use crate::server::{AppState, lock};
use crate::v2::ApiError;

const CODE_SECS: i64 = 300;

/// An approved request waiting for Strata to collect its token.
pub struct AppCode {
    user_id: i64,
    challenge: String,
    device: String,
    created: i64,
}

pub type AppCodes = HashMap<String, AppCode>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/strata/authorize/", get(authorize_page))
        .route("/strata/authorize", post(approve))
        .route("/api/v2/auth/token", post(token))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SignInRequest {
    state: String,
    challenge: String,
    device: String,
}

impl SignInRequest {
    fn valid(&self) -> bool {
        let state_ok = !self.state.is_empty()
            && self.state.len() <= 128
            && self.state.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        let device_ok = !self.device.trim().is_empty()
            && self.device.chars().count() <= 64
            && !self.device.chars().any(char::is_control);
        state_ok && device_ok && is_sha256(&self.challenge)
    }

    fn query(&self) -> String {
        let fields = [("state", &self.state), ("challenge", &self.challenge), ("device", &self.device)];
        serde_urlencoded::to_string(fields).unwrap_or_default()
    }
}

fn bad_request(state: &AppState, viewer: Option<&crate::auth::Viewer>) -> Response {
    let text = "This sign-in link is incomplete. Start again from Strata.";
    pages::message(state, viewer, StatusCode::BAD_REQUEST, "Sign Strata in", text)
}

async fn authorize_page(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    query: Result<Query<SignInRequest>, QueryRejection>,
) -> Response {
    let Ok(Query(request)) = query else { return bad_request(&state, viewer.as_ref()) };
    if !request.valid() {
        return bad_request(&state, viewer.as_ref());
    }
    let viewer = match require(&state, viewer, &format!("/strata/authorize/?{}", request.query())) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let body = html! {
        h1 { "Sign Strata in" }
        @if !viewer.active() {
            p { "Your account is waiting for an admin's approval. Strata can be signed in once it is approved." }
        } @else {
            p { "Strata on " strong { (request.device) } " asks to push modpacks as " strong { (viewer.user.username) } "." }
            @if viewer.teams.is_empty() {
                p.error { "You are not in a team yet. A modpack is published under a team: create or join one on your "
                    a href=(state.urls.path("/account/#teams")) { "account page" } " first." }
            } @else {
                p { "It can publish and update modpacks of " (viewer.team_names().join(", ")) ", and like packages for you. It cannot upload mod files." }
            }
            p.muted { "Approve only if you started this from Strata just now. You can revoke it any time on your account page." }
            form.row method="post" action=(state.urls.path("/strata/authorize")) {
                (csrf_field(&viewer))
                input type="hidden" name="state" value=(request.state);
                input type="hidden" name="challenge" value=(request.challenge);
                input type="hidden" name="device" value=(request.device);
                button type="submit" { "Approve" }
                a href=(state.urls.home()) { "Cancel" }
            }
        }
    };
    pages::private_page(&state, Some(&viewer), "Sign Strata in", body)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApproveForm {
    csrf: String,
    #[serde(flatten)]
    request: SignInRequest,
}

async fn approve(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    headers: HeaderMap,
    Form(form): Form<ApproveForm>,
) -> Response {
    let viewer = match require(&state, viewer, "/account/") {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf) {
        return res;
    }
    let request = form.request;
    if !request.valid() {
        return bad_request(&state, Some(&viewer));
    }
    if !viewer.active() {
        let text = "Your account is waiting for an admin's approval.";
        return pages::message(&state, Some(&viewer), StatusCode::FORBIDDEN, "Not yet", text);
    }
    let code = random_secret();
    let now = db::now();
    {
        let mut codes = lock(&state.app_codes);
        codes.retain(|_, c| now - c.created < CODE_SECS);
        codes.insert(
            hash_secret(&code),
            AppCode {
                user_id: viewer.user.id,
                challenge: request.challenge,
                device: request.device.trim().into(),
                created: now,
            },
        );
    }
    let link = format!(
        "strata://auth?{}",
        serde_urlencoded::to_string([
            ("server", state.config.public_url.as_str()),
            ("code", &code),
            ("state", &request.state)
        ])
        .unwrap_or_default()
    );
    let body = html! {
        h1 { "Strata is signed in" }
        p { "Your browser should switch back to Strata now. If it doesn't, open it:" }
        p { a.button href=(link) { "Open Strata" } }
        p.muted { "Or paste this code into Strata's sign-in window within five minutes:" }
        pre.token { code { (code) } }
    };
    let mut res = pages::private_page(&state, Some(&viewer), "Strata is signed in", body);
    // Browsers follow a refresh to an app link only with the person's agreement; the button covers a refusal.
    let refresh = format!("0;url={link}");
    if let Ok(value) = refresh.parse() {
        res.headers_mut().insert("refresh", value);
    }
    res
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenBody {
    code: String,
    verifier: String,
}

/// `POST /api/v2/auth/token`: trades a code from the approval page, with the secret its challenge was made from, for
/// a token. A code works once, even when the secret is wrong.
async fn token(
    State(state): State<Arc<AppState>>,
    body: Result<Json<TokenBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let refused = || ApiError::bad_request("this code is unknown, used or expired; sign in again from Strata");
    let found = lock(&state.app_codes).remove(&hash_secret(body.code.trim())).ok_or_else(refused)?;
    if db::now() - found.created >= CODE_SECS {
        return Err(refused());
    }
    if sha256_hex(body.verifier.as_bytes()) != found.challenge {
        return Err(ApiError::bad_request("the verifier does not match this sign-in"));
    }
    let user = state.db.user(found.user_id).map_err(ApiError::internal)?.ok_or_else(refused)?;
    match effective_state(&state, &user) {
        UserState::Active => {}
        UserState::Pending => {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "this account is waiting for an admin's approval"));
        }
        UserState::Disabled => return Err(ApiError::new(StatusCode::FORBIDDEN, "this account is disabled")),
    }
    let token = format!("{TOKEN_PREFIX}{}", random_secret());
    let name = format!("Strata on {}", found.device);
    state
        .db
        .create_scoped_token(user.id, &hash_secret(&token), &name, TokenScope::Modpacks)
        .map_err(ApiError::internal)?;
    let teams = state.db.teams_of(user.id).map_err(ApiError::internal)?;
    info!(username = %user.username, "token {name:?} handed to Strata");
    Ok(Json(json!({
        "token": token,
        "username": user.username,
        "teams": teams.iter().map(|(t, _)| json!({"name": t.name})).collect::<Vec<_>>(),
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{StatusCode, header};
    use serde_json::{Value, json};

    use crate::db::{TokenScope, UserState};
    use crate::index::sha256_hex;
    use crate::modpacks::tests::{definition, push_as};
    use crate::testutil::*;

    const VERIFIER: &str = "a-long-random-secret-only-strata-knows";

    async fn exchange(s: &TestServer, code: &str, verifier: &str) -> TestResponse {
        let req = Request::post("/api/v2/auth/token")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"code": code, "verifier": verifier}).to_string()))
            .unwrap();
        s.send(req).await
    }

    fn code_in(page: &str) -> String {
        let start = page.find("code=").expect("a strata://auth link") + 5;
        page[start..start + 64].to_string()
    }

    #[tokio::test]
    async fn strata_signs_in_once_with_its_secret() {
        let s = TestServer::new(accounts_on, &[("valheim/Team-Old-1.0.0.zip", package_zip("Old", "1.0.0", &[]))]).await;
        let challenge = sha256_hex(VERIFIER.as_bytes());
        let query = format!("state=xyz&challenge={challenge}&device=Gaming+PC");
        let page = format!("/strata/authorize/?{query}");

        let signed_out = s.get(&page).await;
        assert_eq!(signed_out.status, StatusCode::SEE_OTHER);
        let next = signed_out.location().split("next=").nth(1).unwrap();
        assert_eq!(urlencode_decode(next), format!("/strata/authorize/?{query}"), "sign-in comes back here");
        assert_eq!(
            s.get("/strata/authorize/?state=xyz&challenge=nothex&device=x").await.status,
            StatusCode::BAD_REQUEST
        );

        let me = s.account("me", UserState::Active);
        s.post_form("/teams", Some(&me), &[("name", "Crew")]).await;
        let asked = s.get_as(&page, &me).await.text();
        assert!(
            asked.contains("Strata on <strong>Gaming PC</strong>") && asked.contains("modpacks of Crew"),
            "{asked}"
        );

        let fields = [("state", "xyz"), ("challenge", challenge.as_str()), ("device", "Gaming PC")];
        let forged = Session { user_id: me.user_id, cookie: me.cookie.clone(), csrf: "stale".into() };
        assert_eq!(s.post_form("/strata/authorize", Some(&forged), &fields).await.status, StatusCode::FORBIDDEN);
        let approved = s.post_form("/strata/authorize", Some(&me), &fields).await;
        assert_eq!(approved.status, StatusCode::OK);
        assert!(
            approved.headers["refresh"]
                .to_str()
                .unwrap()
                .contains("strata://auth?server=http%3A%2F%2Fmodhost.test&code=")
        );
        let text = approved.text();
        assert!(text.contains("&amp;state=xyz"), "{text}");
        let code = code_in(&text);

        let wrong = exchange(&s, &code, "not-the-secret").await;
        assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
        assert_eq!(
            exchange(&s, &code, VERIFIER).await.status,
            StatusCode::BAD_REQUEST,
            "a code works once, even after a wrong secret"
        );

        let code = code_in(&s.post_form("/strata/authorize", Some(&me), &fields).await.text());
        let res = exchange(&s, &code, VERIFIER).await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.text());
        let body: Value = res.json();
        assert_eq!((body["username"].clone(), body["teams"].clone()), (json!("me"), json!([{"name": "Crew"}])));
        let token = body["token"].as_str().unwrap().to_string();
        assert!(token.starts_with("mh_"));
        let tokens = s.state.db.tokens(me.user_id).unwrap();
        assert_eq!((tokens[0].name.as_str(), tokens[0].scope), ("Strata on Gaming PC", TokenScope::Modpacks));
        assert_eq!(exchange(&s, &code, VERIFIER).await.status, StatusCode::BAD_REQUEST);

        let d = json!({"base_revision": null, "definition": definition(json!([]), json!([]))});
        assert_eq!(
            push_as(&s, "/api/v2/communities/valheim/modpacks/Crew/Pack", &token, d).await.status,
            StatusCode::CREATED
        );
        let package = s.publish_with_token("valheim", &token, package_zip("New", "1.0.0", &[])).await;
        assert_eq!(package.status, StatusCode::FORBIDDEN);

        s.state.app_codes.lock().unwrap().values_mut().for_each(|c| c.created -= super::CODE_SECS);
        let code = code_in(&s.post_form("/strata/authorize", Some(&me), &fields).await.text());
        s.state.app_codes.lock().unwrap().values_mut().for_each(|c| c.created -= super::CODE_SECS);
        assert_eq!(exchange(&s, &code, VERIFIER).await.status, StatusCode::BAD_REQUEST, "codes expire");

        let waiting = s.account("waiting", UserState::Pending);
        assert!(s.get_as(&page, &waiting).await.text().contains("waiting for an admin"));
        assert_eq!(s.post_form("/strata/authorize", Some(&waiting), &fields).await.status, StatusCode::FORBIDDEN);
    }

    fn urlencode_decode(s: &str) -> String {
        serde_urlencoded::from_str::<Vec<(String, String)>>(&format!("x={s}")).unwrap().remove(0).1
    }
}
