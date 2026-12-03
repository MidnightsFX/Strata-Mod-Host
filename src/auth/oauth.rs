//! Discord and GitHub sign-in (OAuth2 authorization code). Identities key on the account's numeric id,
//! because names can change.

use serde_json::Value;
use tracing::warn;

use super::Provider;
use crate::config::OAuthApp;
use crate::server::AppState;

#[derive(Debug, Clone)]
pub struct OAuthEndpoints {
    pub authorize: String,
    pub token: String,
    pub user: String,
}

fn app(state: &AppState, provider: Provider) -> Option<(&OAuthApp, &OAuthEndpoints)> {
    match provider {
        Provider::Discord => state.config.auth.discord.as_ref().map(|a| (a, &state.endpoints.discord)),
        Provider::Github => state.config.auth.github.as_ref().map(|a| (a, &state.endpoints.github)),
        Provider::Steam => None,
    }
}

pub fn redirect_uri(state: &AppState, provider: Provider) -> String {
    state.urls.path(&format!("/auth/{}/callback", provider.as_str()))
}

pub fn authorize_url(state: &AppState, provider: Provider, state_value: &str) -> String {
    let Some((app, endpoints)) = app(state, provider) else { return "/signin/".into() };
    let redirect = redirect_uri(state, provider);
    let mut params = vec![
        ("client_id", app.client_id.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("response_type", "code"),
        ("state", state_value),
    ];
    if provider == Provider::Discord {
        params.push(("scope", "identify"));
    }
    format!("{}?{}", endpoints.authorize, serde_urlencoded::to_string(params).unwrap_or_default())
}

/// Trades the code for a token and reads the account; returns the identity key and a display name.
pub async fn verify(
    state: &AppState,
    provider: Provider,
    params: &[(String, String)],
) -> Result<(String, String), String> {
    let label = provider.label();
    let (app, endpoints) = app(state, provider).ok_or("That sign-in method is not enabled.")?;
    let code = params
        .iter()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.as_str())
        .ok_or(format!("{label} did not send a sign-in code. Please try again."))?;
    let redirect = redirect_uri(state, provider);
    let failed = |what: &str, e: &dyn std::fmt::Display| {
        warn!("{label} sign-in: {what}: {e}");
        format!("{label} did not confirm the sign-in. Please try again.")
    };

    let token: Value = async {
        state
            .http
            .post(&endpoints.token)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&[
                ("client_id", app.client_id.as_str()),
                ("client_secret", app.client_secret.as_str()),
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect.as_str()),
            ])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }
    .await
    .map_err(|e: reqwest::Error| failed("token exchange", &e))?;
    let access = token["access_token"].as_str().ok_or_else(|| failed("token exchange", &token))?;

    let user: Value = async {
        state
            .http
            .get(&endpoints.user)
            .bearer_auth(access)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }
    .await
    .map_err(|e: reqwest::Error| failed("reading the account", &e))?;
    let id = match &user["id"] {
        Value::String(s) if !s.is_empty() => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return Err(failed("reading the account", &"no id")),
    };
    let display = match provider {
        Provider::Discord => user["global_name"].as_str().or(user["username"].as_str()),
        _ => user["login"].as_str(),
    }
    .filter(|s| !s.trim().is_empty())
    .map_or_else(|| format!("{label} user"), str::to_string);
    Ok((format!("{}:{id}", provider.as_str()), display))
}

#[cfg(test)]
mod tests {
    use crate::config::OAuthApp;
    use crate::db::UserState;
    use crate::testutil::*;

    async fn server() -> (TestServer, MockProviders) {
        let mock = MockProviders::start().await;
        let app = || Some(OAuthApp { enabled: true, client_id: "client".into(), client_secret: "secret".into() });
        let s = TestServer::with_endpoints(
            |c| {
                c.auth.discord = app();
                c.auth.github = app();
            },
            &[],
            mock.endpoints(),
        )
        .await;
        (s, mock)
    }

    /// Starts a sign-in as the browser holding `session` (if any); returns the state value and auth cookie.
    async fn begin(s: &TestServer, provider: &str, query: &str, session: Option<&str>) -> (String, String) {
        let headers: Vec<(&str, &str)> = session.map(|c| ("cookie", c)).into_iter().collect();
        let res = s.get_with(&format!("/auth/{provider}/{query}"), &headers).await;
        assert_eq!(res.status, 303, "{}", res.text());
        let location = res.location().to_string();
        assert!(location.contains("client_id=client"), "{location}");
        assert!(
            location.contains(&format!("redirect_uri=http%3A%2F%2Fmodhost.test%2Fauth%2F{provider}%2Fcallback")),
            "{location}"
        );
        let cookie = res.cookie("strata_mod_host_auth").unwrap();
        (cookie.split_once('=').unwrap().1.to_string(), cookie)
    }

    async fn come_back(s: &TestServer, provider: &str, cookies: &str, state: &str, code: &str) -> TestResponse {
        s.get_with(&format!("/auth/{provider}/callback?code={code}&state={state}"), &[("cookie", cookies)]).await
    }

    #[tokio::test]
    async fn discord_and_github_sign_in_by_account_id() {
        let (s, _mock) = server().await;
        let (state, cookie) = begin(&s, "discord", "", None).await;
        let res = come_back(&s, "discord", &cookie, &state, "good").await;
        assert_eq!(res.status, 303, "{}", res.text());
        assert!(res.cookie("strata_mod_host_session").is_some());
        let identity = s.state.db.identity(&format!("discord:{DISCORD_ID}")).unwrap().unwrap();
        assert_eq!(identity.display, "Nelly");
        let user = s.state.db.user(identity.user_id).unwrap().unwrap();
        assert_eq!((user.username.as_str(), user.state), ("Nelly", UserState::Pending));

        let (state, cookie) = begin(&s, "github", "", None).await;
        assert_eq!(come_back(&s, "github", &cookie, &state, "good").await.status, 303);
        let identity = s.state.db.identity(&format!("github:{GITHUB_ID}")).unwrap().unwrap();
        assert_eq!(s.state.db.user(identity.user_id).unwrap().unwrap().username, "octocat");
    }

    #[tokio::test]
    async fn refuses_a_wrong_state_or_code() {
        let (s, _mock) = server().await;
        let (_, cookie) = begin(&s, "discord", "", None).await;
        assert_eq!(come_back(&s, "discord", &cookie, "not-the-state", "good").await.status, 400);

        let (state, cookie) = begin(&s, "discord", "", None).await;
        assert_eq!(come_back(&s, "github", &cookie, &state, "good").await.status, 400, "the state belongs to Discord");

        let (state, cookie) = begin(&s, "github", "", None).await;
        assert_eq!(come_back(&s, "github", &cookie, &state, "forged").await.status, 400);
        // A callback uses up its sign-in, so the same state cannot be tried again.
        assert_eq!(come_back(&s, "github", &cookie, &state, "good").await.status, 400);

        let (state, cookie) = begin(&s, "github", "", None).await;
        let cancelled = s
            .get_with(&format!("/auth/github/callback?error=access_denied&state={state}"), &[("cookie", &cookie)])
            .await;
        assert_eq!(cancelled.status, 400);
        assert!(s.state.db.users().unwrap().is_empty());
        assert_eq!(s.get("/auth/steam/").await.status, 404, "Steam is not enabled here");
    }

    #[tokio::test]
    async fn linking_adds_a_method_to_the_signed_in_account() {
        let (s, _mock) = server().await;
        let me = s.account("me", UserState::Active);
        let (state, auth) = begin(&s, "github", "?link=true", Some(&me.cookie)).await;
        let res = come_back(&s, "github", &format!("{}; {auth}", me.cookie), &state, "good").await;
        assert_eq!(res.status, 303, "{}", res.text());
        assert!(res.location().ends_with("/account/?n=linked"));
        let identity = s.state.db.identity(&format!("github:{GITHUB_ID}")).unwrap().unwrap();
        assert_eq!(identity.user_id, me.user_id);
        assert_eq!(s.state.db.identities(me.user_id).unwrap().len(), 2);

        // Signing in with GitHub now reaches the same account.
        let (state, auth) = begin(&s, "github", "", None).await;
        assert_eq!(come_back(&s, "github", &auth, &state, "good").await.status, 303);
        assert_eq!(s.state.db.users().unwrap().len(), 1);

        // Someone else cannot link the same GitHub account.
        let other = s.account("other", UserState::Active);
        let (state, auth) = begin(&s, "github", "?link=true", Some(&other.cookie)).await;
        let res = come_back(&s, "github", &format!("{}; {auth}", other.cookie), &state, "good").await;
        assert_eq!(res.status, 409);

        // Linking needs a signed-in browser.
        let res = s.get("/auth/github/?link=true").await;
        assert_eq!(res.status, 303);
        assert!(res.location().contains("/signin/"), "{}", res.location());
    }
}
