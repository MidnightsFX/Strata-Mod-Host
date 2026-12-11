//! Likes: an account likes a package, whatever its version, through the API with any of its tokens or with the button
//! on the package's page. The API and the site read counts live; the v1 listing takes them at each rescan.

use std::sync::Arc;

use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tracing::error;

use crate::auth::{self, MaybeViewer, check_form, see_other};
use crate::pages;
use crate::publish::{Uploader, authenticate};
use crate::server::AppState;
use crate::v2::{ApiError, find_community, find_package};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v2/communities/{c}/packages/{owner}/{name}/like", get(like_api).put(like_api).delete(like_api))
        .route("/c/{c}/p/{owner}/{name}/like", post(like_form))
}

/// `GET` reads, `PUT` likes and `DELETE` unlikes; each answers with the token's account's like and the package's count.
async fn like_api(
    State(state): State<Arc<AppState>>,
    Path((c, owner, name)): Path<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let set = match method {
        Method::PUT => Some(true),
        Method::DELETE => Some(false),
        _ => None,
    };
    let user_id = match authenticate(&state, &headers, set.is_some())? {
        Uploader::User { id, .. } => id,
        Uploader::Publisher(_) => {
            let message = "a publishers token from the server's config is not an account, so it cannot like packages";
            return Err(ApiError::new(StatusCode::FORBIDDEN, message));
        }
    };
    let index = state.index();
    let community = find_community(&index, &c)?;
    let p = find_package(community, &owner, &name)?;
    if let Some(liked) = set {
        state.db.set_like(&community.id, &p.full_name, user_id, liked).map_err(ApiError::internal)?;
    }
    let (liked, likes) = state.db.likes(&community.id, &p.full_name, Some(user_id)).map_err(ApiError::internal)?;

    #[derive(Serialize)]
    struct Out {
        liked: bool,
        likes: u64,
    }
    Ok(Json(Out { liked, likes }).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LikeForm {
    csrf: String,
    liked: bool,
}

async fn like_form(
    State(state): State<Arc<AppState>>,
    MaybeViewer(viewer): MaybeViewer,
    Path((c, owner, name)): Path<(String, String, String)>,
    headers: HeaderMap,
    Form(form): Form<LikeForm>,
) -> Response {
    let page = format!("/c/{c}/p/{owner}/{name}/");
    let viewer = match auth::require(&state, viewer, &page) {
        Ok(v) => v,
        Err(res) => return res,
    };
    if let Err(res) = check_form(&state, &headers, Some(&viewer), &form.csrf) {
        return res;
    }
    if !viewer.active() {
        let message = "Your account can like packages once an admin approves it.";
        return pages::message(&state, Some(&viewer), StatusCode::FORBIDDEN, "Like", message);
    }
    let index = state.index();
    let Some(p) = index.community(&c).and_then(|community| community.package(&owner, &name)) else {
        return pages::not_found(&state, Some(&viewer), "There is no such package.");
    };
    if let Err(e) = state.db.set_like(&c, &p.full_name, viewer.user.id, form.liked) {
        error!("saving a like failed: {e}");
        let status = StatusCode::INTERNAL_SERVER_ERROR;
        return pages::message(&state, Some(&viewer), status, "Something went wrong", "Please try again.");
    }
    see_other(&state, &page, Vec::new())
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, header};
    use serde_json::{Value, json};

    use super::*;
    use crate::auth::hash_secret;
    use crate::config::Publisher;
    use crate::db::{TokenScope, UserState};
    use crate::testutil::*;

    const PUBLISHER: &str = "token-for-team-0001";
    const LIKE: &str = "/api/v2/communities/valheim/packages/Team/Mod/like";
    const PAGE: &str = "/c/valheim/p/Team/Mod/";
    const FORM: &str = "/c/valheim/p/Team/Mod/like";

    async fn server() -> TestServer {
        TestServer::new(
            |c| {
                accounts_on(c);
                c.publishers =
                    vec![Publisher { name: "ci".into(), token: PUBLISHER.into(), owners: vec!["Team".into()] }];
            },
            &[
                ("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[])),
                ("valheim/Team-Mod-1.1.0.zip", package_zip("Mod", "1.1.0", &[])),
                ("valheim/Team-Lib-1.0.0.zip", package_zip("Lib", "1.0.0", &[])),
            ],
        )
        .await
    }

    /// An account and one of its tokens; `TokenScope::Modpacks` is the kind Strata gets by signing in.
    fn account_token(s: &TestServer, username: &str, state: UserState, scope: TokenScope) -> (i64, String) {
        let user_id = s.account(username, state).user_id;
        let token = format!("mh_{username}-0000000000000000");
        s.state.db.create_scoped_token(user_id, &hash_secret(&token), "t", scope).unwrap();
        (user_id, token)
    }

    async fn call(s: &TestServer, method: &str, uri: &str, token: Option<&str>) -> TestResponse {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        s.send(req.body(Body::empty()).unwrap()).await
    }

    async fn ok(res: TestResponse) -> Value {
        assert_eq!(res.status, StatusCode::OK, "{}", res.text());
        res.json()
    }

    #[tokio::test]
    async fn accounts_like_and_unlike_through_the_api() {
        let s = server().await;
        let (alice_id, alice) = account_token(&s, "alice", UserState::Active, TokenScope::All);
        let (_, strata) = account_token(&s, "bob", UserState::Active, TokenScope::Modpacks);

        assert_eq!(ok(call(&s, "GET", LIKE, Some(&alice)).await).await, json!({"liked": false, "likes": 0}));
        assert!(s.state.db.tokens(alice_id).unwrap()[0].last_used.is_none(), "reading is not a use");
        for _ in 0..2 {
            assert_eq!(ok(call(&s, "PUT", LIKE, Some(&alice)).await).await, json!({"liked": true, "likes": 1}));
        }
        assert!(s.state.db.tokens(alice_id).unwrap()[0].last_used.is_some());
        let res = ok(call(&s, "PUT", LIKE, Some(&strata)).await).await;
        assert_eq!(res, json!({"liked": true, "likes": 2}), "Strata's modpack token likes too");
        assert_eq!(ok(call(&s, "GET", LIKE, Some(&alice)).await).await, json!({"liked": true, "likes": 2}));
        for _ in 0..2 {
            assert_eq!(ok(call(&s, "DELETE", LIKE, Some(&alice)).await).await, json!({"liked": false, "likes": 1}));
        }

        assert_eq!(s.get("/api/v2/communities/valheim/packages/Team/Mod").await.json()["likes"], 1);
        let listed = s.get("/api/v2/communities/valheim/packages?sort=name").await.json();
        let likes: Vec<(&str, &Value)> =
            listed["packages"].as_array().unwrap().iter().map(|p| (p["name"].as_str().unwrap(), &p["likes"])).collect();
        assert_eq!(likes, [("Lib", &json!(0)), ("Mod", &json!(1))]);
        let lookup = Request::post("/api/v2/communities/valheim/packages/lookup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"ids": ["Team-Mod-1.0.0"]}).to_string()))
            .unwrap();
        assert_eq!(s.send(lookup).await.json()["results"][0]["package"]["likes"], 1, "a like is the package's");

        s.rescan().await;
        let v1: Vec<Value> = s.get("/c/valheim/api/v1/package/").await.json_as();
        let rating = |name: &str| v1.iter().find(|p| p["name"] == name).unwrap()["rating_score"].clone();
        assert_eq!((rating("Mod"), rating("Lib")), (json!(1), json!(0)));
    }

    #[tokio::test]
    async fn only_approved_accounts_like_known_packages() {
        let s = server().await;
        assert_eq!(call(&s, "GET", LIKE, None).await.status, StatusCode::UNAUTHORIZED);
        let unknown = call(&s, "PUT", LIKE, Some("mh_unknown-0000000000000")).await;
        assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);
        assert!(unknown.json()["error"].as_str().unwrap().contains("Bearer"));

        let publisher = call(&s, "PUT", LIKE, Some(PUBLISHER)).await;
        assert_eq!(publisher.status, StatusCode::FORBIDDEN);
        assert!(publisher.json()["error"].as_str().unwrap().contains("not an account"));
        let (_, waiting) = account_token(&s, "waiting", UserState::Pending, TokenScope::All);
        let res = call(&s, "PUT", LIKE, Some(&waiting)).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN);
        assert_eq!(res.json(), json!({"error": "this account is waiting for an admin's approval"}));
        let (_, disabled) = account_token(&s, "disabled", UserState::Disabled, TokenScope::All);
        let res = call(&s, "GET", LIKE, Some(&disabled)).await;
        assert_eq!((res.status, res.json()), (StatusCode::FORBIDDEN, json!({"error": "this account is disabled"})));

        let (_, alice) = account_token(&s, "alice", UserState::Active, TokenScope::All);
        for uri in
            ["/api/v2/communities/nope/packages/Team/Mod/like", "/api/v2/communities/valheim/packages/team/Mod/like"]
        {
            for method in ["GET", "PUT", "DELETE"] {
                let res = call(&s, method, uri, Some(&alice)).await;
                assert_eq!(res.status, StatusCode::NOT_FOUND, "{method} {uri}");
                assert!(res.json()["error"].is_string());
            }
        }
        assert!(s.state.db.all_like_counts().unwrap().is_empty());
        assert_eq!(s.get("/api/v2/communities/valheim/packages/Team/Mod/1.1.0").await.status, StatusCode::OK);
    }

    #[tokio::test]
    async fn the_package_page_likes_and_unlikes() {
        let s = server().await;
        let count = |n: u64| format!("</svg>{n}<span class=\"sr\"> Likes</span>");
        let anonymous = s.get(PAGE).await.text();
        assert!(anonymous.contains(&count(0)), "{anonymous}");
        assert!(anonymous.contains(
            "href=\"http://modhost.test/signin/?next=%2Fc%2Fvalheim%2Fp%2FTeam%2FMod%2F\">Sign in to like</a>"
        ));
        let res = s.post_form(FORM, None, &[("liked", "true")]).await;
        assert!(res.location().starts_with("http://modhost.test/signin/?next="), "{}", res.location());

        let me = s.account("me", UserState::Active);
        let page = s.get_as(PAGE, &me).await.text();
        assert!(
            page.contains("name=\"liked\" value=\"true\"") && page.contains("aria-pressed=\"false\">Like</button>")
        );
        let res = s.post_form(FORM, Some(&me), &[("liked", "true")]).await;
        assert_eq!(res.location(), "http://modhost.test/c/valheim/p/Team/Mod/", "{}", res.text());
        let page = s.get_as(PAGE, &me).await.text();
        assert!(
            page.contains("name=\"liked\" value=\"false\"") && page.contains("aria-pressed=\"true\">Liked</button>")
        );
        assert!(s.get(PAGE).await.text().contains(&count(1)), "everyone sees the count");

        let stale = Session { user_id: me.user_id, cookie: me.cookie.clone(), csrf: "stale".into() };
        assert_eq!(s.post_form(FORM, Some(&stale), &[("liked", "false")]).await.status, StatusCode::FORBIDDEN);
        s.post_form(FORM, Some(&me), &[("liked", "false")]).await;
        assert_eq!(s.state.db.likes("valheim", "Team-Mod", Some(me.user_id)).unwrap(), (false, 0));

        let waiting = s.account("waiting", UserState::Pending);
        let page = s.get_as(PAGE, &waiting).await.text();
        assert!(page.contains(&count(0)) && !page.contains("name=\"liked\"") && !page.contains("Sign in to like"));
        assert_eq!(s.post_form(FORM, Some(&waiting), &[("liked", "true")]).await.status, StatusCode::FORBIDDEN);
        let missing = s.post_form("/c/valheim/p/Team/Nope/like", Some(&me), &[("liked", "true")]).await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_server_without_accounts_shows_only_likes_it_kept() {
        let s = TestServer::new(|_| {}, &[("valheim/Team-Mod-1.0.0.zip", package_zip("Mod", "1.0.0", &[]))]).await;
        assert!(!s.get(PAGE).await.text().contains("Likes"));
        let earlier = s.account("earlier", UserState::Active);
        s.state.db.set_like("valheim", "Team-Mod", earlier.user_id, true).unwrap();
        let page = s.get(PAGE).await.text();
        assert!(page.contains("</svg>1<span class=\"sr\"> Likes</span>") && !page.contains("Sign in to like"));
    }
}
