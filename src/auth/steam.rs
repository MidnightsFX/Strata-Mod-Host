//! Steam sign-in (OpenID 2.0). It needs no registration or secret; Steam vouches for the SteamID64.

use serde_json::Value;
use tracing::warn;

use crate::server::AppState;

const CLAIMED_ID_PREFIX: &str = "https://steamcommunity.com/openid/id/";

fn return_to(state: &AppState, state_value: &str) -> String {
    format!("{}?state={state_value}", state.urls.path("/auth/steam/callback"))
}

pub fn login_url(state: &AppState, state_value: &str) -> String {
    let return_to = return_to(state, state_value);
    let realm = state.urls.home();
    let select = "http://specs.openid.net/auth/2.0/identifier_select";
    let params = [
        ("openid.ns", "http://specs.openid.net/auth/2.0"),
        ("openid.mode", "checkid_setup"),
        ("openid.return_to", return_to.as_str()),
        ("openid.realm", realm.as_str()),
        ("openid.identity", select),
        ("openid.claimed_id", select),
    ];
    format!("{}?{}", state.endpoints.steam_login, serde_urlencoded::to_string(params).unwrap_or_default())
}

/// Checks Steam's answer and asks Steam to confirm its signature; returns the identity key and a display name.
pub async fn verify(
    state: &AppState,
    params: &[(String, String)],
    state_value: &str,
) -> Result<(String, String), String> {
    let get = |name: &str| params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let refused = "Steam did not confirm the sign-in. Please try again.";
    if get("openid.mode") != Some("id_res")
        || get("openid.op_endpoint") != Some(state.endpoints.steam_login.as_str())
        || get("openid.return_to") != Some(return_to(state, state_value).as_str())
    {
        return Err(refused.into());
    }
    let claimed = get("openid.claimed_id").unwrap_or_default();
    let steam_id = claimed
        .strip_prefix(CLAIMED_ID_PREFIX)
        .filter(|id| id.len() == 17 && id.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(refused)?;
    if get("openid.identity") != Some(claimed) {
        return Err(refused.into());
    }

    let mut check: Vec<(&str, &str)> =
        params.iter().filter(|(k, _)| k.starts_with("openid.")).map(|(k, v)| (k.as_str(), v.as_str())).collect();
    for (k, v) in &mut check {
        if *k == "openid.mode" {
            *v = "check_authentication";
        }
    }
    let answer = async {
        state.http.post(&state.endpoints.steam_login).form(&check).send().await?.error_for_status()?.text().await
    }
    .await
    .map_err(|e| {
        warn!("Steam check_authentication failed: {e}");
        "Steam could not be reached to confirm the sign-in. Please try again."
    })?;
    if !answer.lines().any(|line| line.trim() == "is_valid:true") {
        return Err(refused.into());
    }
    let display = persona_name(state, steam_id).await.unwrap_or_else(|| format!("Steam user {}", &steam_id[13..]));
    Ok((format!("steam:{steam_id}"), display))
}

/// The Steam name, when the config has a Web API key.
async fn persona_name(state: &AppState, steam_id: &str) -> Option<String> {
    let key = state.config.auth.steam.as_ref().map(|s| s.api_key.as_str()).filter(|k| !k.is_empty())?;
    let url = format!("{}/ISteamUser/GetPlayerSummaries/v2/", state.endpoints.steam_api);
    let result = async {
        state
            .http
            .get(&url)
            .query(&[("key", key), ("steamids", steam_id)])
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await
    }
    .await;
    match result {
        Ok(v) => {
            v["response"]["players"][0]["personaname"].as_str().map(str::to_string).filter(|n| !n.trim().is_empty())
        }
        Err(e) => {
            // Without the URL: it carries the API key.
            warn!("reading the Steam name failed: {}", e.without_url());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use crate::auth::hash_secret;
    use crate::config::{Config, Signups, SteamAuth};
    use crate::db::{self, UserState};
    use crate::testutil::*;

    const STEAM_ID: &str = "76561198012345678";

    async fn server(edit: impl FnOnce(&mut Config)) -> (TestServer, MockProviders) {
        let mock = MockProviders::start().await;
        let s = TestServer::with_endpoints(
            |c| {
                c.auth.steam = Some(SteamAuth { enabled: true, api_key: String::new() });
                edit(c);
            },
            &[],
            mock.endpoints(),
        )
        .await;
        (s, mock)
    }

    /// Starts a sign-in; returns the state value and the cookie that carries it.
    async fn begin(s: &TestServer, query: &str) -> (String, String) {
        let res = s.get(&format!("/auth/steam/{query}")).await;
        assert_eq!(res.status, 303, "{}", res.text());
        let cookie = res.cookie("strata_mod_host_auth").unwrap();
        let state = cookie.split_once('=').unwrap().1.to_string();
        assert!(res.location().contains(&format!("state%3D{state}")), "{}", res.location());
        (state, cookie)
    }

    fn answer(mock: &MockProviders, state: &str) -> Vec<(String, String)> {
        let claimed = format!("https://steamcommunity.com/openid/id/{STEAM_ID}");
        [
            ("openid.ns", "http://specs.openid.net/auth/2.0".to_string()),
            ("openid.mode", "id_res".into()),
            ("openid.op_endpoint", format!("{}/openid/login", mock.base)),
            ("openid.claimed_id", claimed.clone()),
            ("openid.identity", claimed),
            ("openid.return_to", format!("http://modhost.test/auth/steam/callback?state={state}")),
            ("openid.response_nonce", "2026-12-01T00:00:00Zabc".into()),
            ("openid.assoc_handle", "1234567890".into()),
            ("openid.signed", "signed,op_endpoint,claimed_id,identity,return_to,response_nonce,assoc_handle".into()),
            ("openid.sig", "c2lnbmF0dXJl".into()),
            ("state", state.into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    async fn come_back(s: &TestServer, cookie: &str, params: &[(String, String)]) -> TestResponse {
        let query = serde_urlencoded::to_string(params).unwrap();
        s.get_with(&format!("/auth/steam/callback?{query}"), &[("cookie", cookie)]).await
    }

    #[tokio::test]
    async fn signs_in_and_creates_a_pending_account() {
        let (s, mock) = server(|_| {}).await;
        let (state, cookie) = begin(&s, "?next=/upload/").await;
        let res = come_back(&s, &cookie, &answer(&mock, &state)).await;
        assert_eq!(res.status, 303, "{}", res.text());
        assert_eq!(res.location(), "http://modhost.test/upload/");
        let session = res.set_cookie("strata_mod_host_session").unwrap();
        assert!(session.contains("HttpOnly") && session.contains("SameSite=Lax") && !session.contains("Secure"));
        assert!(res.set_cookie("strata_mod_host_auth").unwrap().contains("Max-Age=0"));

        let identity = s.state.db.identity(&format!("steam:{STEAM_ID}")).unwrap().unwrap();
        assert_eq!(s.state.db.user(identity.user_id).unwrap().unwrap().state, UserState::Pending);
        let page = s.get_with("/account/", &[("cookie", &res.cookie("strata_mod_host_session").unwrap())]).await;
        assert_eq!(page.status, 200);
        assert!(page.text().contains("waiting for an admin"), "{}", page.text());

        // Signing in again reaches the same account.
        let (state, cookie) = begin(&s, "").await;
        assert_eq!(come_back(&s, &cookie, &answer(&mock, &state)).await.status, 303);
        assert_eq!(s.state.db.users().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_admin_listed_in_the_config_is_active_at_once() {
        let (s, mock) = server(|c| c.admins = vec![format!("steam:{STEAM_ID}")]).await;
        let (state, cookie) = begin(&s, "").await;
        let res = come_back(&s, &cookie, &answer(&mock, &state)).await;
        assert_eq!(res.status, 303);
        let identity = s.state.db.identity(&format!("steam:{STEAM_ID}")).unwrap().unwrap();
        assert_eq!(s.state.db.user(identity.user_id).unwrap().unwrap().state, UserState::Active);
        let admin = s.get_with("/admin/", &[("cookie", &res.cookie("strata_mod_host_session").unwrap())]).await;
        assert_eq!(admin.status, 200);
    }

    #[tokio::test]
    async fn refuses_answers_that_do_not_check_out() {
        let (s, mock) = server(|_| {}).await;
        let tamper: [(&str, &str); 5] = [
            ("openid.op_endpoint", "https://evil.example/openid/login"),
            ("openid.claimed_id", "https://steamcommunity.com/openid/id/123"),
            ("openid.identity", "https://steamcommunity.com/openid/id/76561198099999999"),
            ("openid.return_to", "http://modhost.test/auth/steam/callback?state=other"),
            ("openid.mode", "cancel"),
        ];
        for (key, value) in tamper {
            let (state, cookie) = begin(&s, "").await;
            let mut params = answer(&mock, &state);
            params.iter_mut().find(|(k, _)| k == key).unwrap().1 = value.into();
            let res = come_back(&s, &cookie, &params).await;
            assert_eq!(res.status, 400, "{key}");
            assert!(res.cookie("strata_mod_host_session").is_none(), "{key}");
        }

        // The callback must come back to the browser that started it.
        let (state, _) = begin(&s, "").await;
        assert_eq!(come_back(&s, "strata_mod_host_auth=someone-else", &answer(&mock, &state)).await.status, 400);
        assert_eq!(come_back(&s, "", &answer(&mock, &state)).await.status, 400);

        mock.steam_valid.store(false, Ordering::SeqCst);
        let (state, cookie) = begin(&s, "").await;
        assert_eq!(come_back(&s, &cookie, &answer(&mock, &state)).await.status, 400);
        assert!(s.state.db.users().unwrap().is_empty());
    }

    #[tokio::test]
    async fn invite_only_needs_an_invite_that_works_once() {
        let (s, mock) = server(|c| c.signups = Signups::Invite).await;
        let (state, cookie) = begin(&s, "").await;
        assert_eq!(come_back(&s, &cookie, &answer(&mock, &state)).await.status, 403);

        let admin = s.account("admin", UserState::Active);
        let code = "a".repeat(64);
        s.state.db.create_invite(&hash_secret(&code), admin.user_id, "for a friend", db::now() + 60).unwrap();
        assert_eq!(s.get(&format!("/invite/{code}/")).await.status, 200);
        let (state, cookie) = begin(&s, &format!("?invite={code}")).await;
        let res = come_back(&s, &cookie, &answer(&mock, &state)).await;
        assert_eq!(res.status, 303, "{}", res.text());
        let identity = s.state.db.identity(&format!("steam:{STEAM_ID}")).unwrap().unwrap();
        assert_eq!(s.state.db.user(identity.user_id).unwrap().unwrap().state, UserState::Active);
        assert_eq!(s.get(&format!("/invite/{code}/")).await.status, 410);

        let expired = "b".repeat(64);
        s.state.db.create_invite(&hash_secret(&expired), admin.user_id, "", db::now() - 1).unwrap();
        assert_eq!(s.get(&format!("/invite/{expired}/")).await.status, 410);
    }

    #[tokio::test]
    async fn cookies_are_secure_on_https_and_sign_out_ends_the_session() {
        let (s, mock) = server(|c| c.public_url = "https://mods.example".into()).await;
        let (state, cookie) = begin(&s, "").await;
        let mut params = answer(&mock, &state);
        params.iter_mut().find(|(k, _)| k == "openid.return_to").unwrap().1 =
            format!("https://mods.example/auth/steam/callback?state={state}");
        let res = come_back(&s, &cookie, &params).await;
        assert_eq!(res.status, 303, "{}", res.text());
        assert!(res.set_cookie("strata_mod_host_session").unwrap().contains("; Secure"));

        let session = res.cookie("strata_mod_host_session").unwrap();
        let account = s.get_with("/account/", &[("cookie", &session)]).await;
        let csrf = account.text().split("name=\"csrf\" value=\"").nth(1).unwrap()[..64].to_string();
        let signout = s
            .send(
                axum::http::Request::post("/signout")
                    .header("cookie", &session)
                    .header("origin", "https://mods.example")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(axum::body::Body::from(format!("csrf={csrf}")))
                    .unwrap(),
            )
            .await;
        assert_eq!(signout.status, 303);
        assert!(signout.set_cookie("strata_mod_host_session").unwrap().contains("Max-Age=0"));
        let after = s.get_with("/account/", &[("cookie", &session)]).await;
        assert_eq!(after.status, 303, "the old cookie no longer signs in");
    }
}
