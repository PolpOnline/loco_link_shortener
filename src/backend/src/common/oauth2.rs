//! Minimal OAuth2 authorization-code flow built on the `oauth2` crate.
//!
//! It replaces `loco-oauth2`, which still targets SeaORM 1.x / Loco 0.16.

use std::collections::BTreeMap;
use std::fmt::Debug;

use axum::{
    Extension, RequestPartsExt,
    extract::{FromRef, FromRequestParts, Query, State},
    http::{HeaderMap, StatusCode, request::Parts},
    response::{IntoResponse, Redirect, Response},
};
use axum_extra::extract::cookie::{Cookie, Key, PrivateCookieJar, SameSite};
use axum_session::{DatabasePool, Session};
use chrono::{Duration as ChronoDuration, Utc};
use loco_rs::prelude::*;
use oauth2::{
    AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointNotSet, EndpointSet,
    RedirectUrl, Scope, TokenResponse, TokenUrl, basic::BasicClient,
};
use serde::Deserialize;

use crate::models::{
    _entities::{o_auth2_sessions, users},
    users::OAuth2UserProfile,
};

const CSRF_SESSION_KEY: &str = "CSRF_TOKEN";
const SESSION_COOKIE_NAME: &str = "sid";

type ConfiguredClient =
    BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

#[derive(Debug, Clone, Deserialize)]
pub struct OAuth2Config {
    pub secret_key: Option<String>,
    pub authorization_code: Vec<AuthorizationCodeConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthorizationCodeConfig {
    pub client_identifier: String,
    pub client_credentials: Credentials,
    pub url_config: UrlConfig,
    pub cookie_config: CookieConfig,
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Credentials {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UrlConfig {
    pub auth_url: String,
    pub token_url: String,
    pub redirect_url: String,
    pub profile_url: String,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CookieConfig {
    pub protected_url: Option<String>,
}

#[derive(Clone)]
struct OAuth2Client {
    client: ConfiguredClient,
    scopes: Vec<String>,
    profile_url: String,
    protected_url: Option<String>,
    timeout_seconds: u64,
}

/// OAuth2 clients and the key used to encrypt the session cookie.
#[derive(Clone)]
pub struct OAuth2ClientStore {
    clients: BTreeMap<String, OAuth2Client>,
    key: Key,
    http_client: reqwest::Client,
    token_http_client: oauth2::reqwest::Client,
}

impl OAuth2ClientStore {
    /// Builds the store from the `settings.oauth2` configuration object.
    pub fn new(config: OAuth2Config) -> Result<Self> {
        let key = match config.secret_key.filter(|value| !value.is_empty()) {
            Some(value) => {
                let bytes: Vec<u8> = value
                    .split(',')
                    .filter_map(|part| part.trim().parse::<u8>().ok())
                    .collect();
                if bytes.len() >= 32 {
                    Key::from(&bytes)
                } else {
                    tracing::warn!("OAUTH_PRIVATE_KEY is too short; generating an ephemeral key");
                    Key::generate()
                }
            }
            None => Key::generate(),
        };

        let http_client = reqwest::ClientBuilder::new()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                Error::Message(format!("Could not build OAuth2 HTTP client: {error}"))
            })?;

        // `oauth2` 5 ships its own reqwest 0.12 client for token requests.
        let token_http_client = oauth2::reqwest::ClientBuilder::new()
            .redirect(oauth2::reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                Error::Message(format!("Could not build token HTTP client: {error}"))
            })?;

        let mut clients = BTreeMap::new();
        for grant in config.authorization_code {
            let client = BasicClient::new(ClientId::new(grant.client_credentials.client_id))
                .set_client_secret(ClientSecret::new(grant.client_credentials.client_secret))
                .set_auth_uri(
                    AuthUrl::new(grant.url_config.auth_url)
                        .map_err(|error| Error::Message(format!("Invalid auth_url: {error}")))?,
                )
                .set_token_uri(
                    TokenUrl::new(grant.url_config.token_url)
                        .map_err(|error| Error::Message(format!("Invalid token_url: {error}")))?,
                )
                .set_redirect_uri(
                    RedirectUrl::new(grant.url_config.redirect_url).map_err(|error| {
                        Error::Message(format!("Invalid redirect_url: {error}"))
                    })?,
                );

            clients.insert(
                grant.client_identifier,
                OAuth2Client {
                    client,
                    scopes: grant.url_config.scopes,
                    profile_url: grant.url_config.profile_url,
                    protected_url: grant.cookie_config.protected_url,
                    timeout_seconds: grant.timeout_seconds.unwrap_or(600),
                },
            );
        }

        Ok(Self {
            clients,
            key,
            http_client,
            token_http_client,
        })
    }

    fn client(&self, identifier: &str) -> Result<&OAuth2Client> {
        self.clients
            .get(identifier)
            .ok_or_else(|| Error::Message(format!("OAuth2 client '{identifier}' not found")))
    }
}

/// Starts the authorization-code flow: stores the CSRF state in the session
/// and returns the provider's authorization URL.
pub async fn authorization_url<T: DatabasePool + Clone + Debug + Sync + Send + 'static>(
    session: Session<T>,
    Extension(store): Extension<OAuth2ClientStore>,
) -> Result<Response<String>> {
    let oauth_client = store.client("google")?;
    let (auth_url, csrf_token) = oauth_client
        .client
        .authorize_url(CsrfToken::new_random)
        .add_scopes(
            oauth_client
                .scopes
                .iter()
                .map(|scope| Scope::new(scope.clone())),
        )
        .url();

    session.set(CSRF_SESSION_KEY, csrf_token.secret().clone());

    let mut response = Response::new(auth_url.to_string());
    response
        .headers_mut()
        .append("Access-Control-Allow-Credentials", "true".parse().unwrap());
    Ok(response)
}

#[derive(Debug, Deserialize)]
pub struct AuthParams {
    code: String,
    state: String,
}

/// Exchanges the callback code, persists the user and OAuth2 session, sets a
/// short-lived encrypted cookie and redirects to the protected URL.
pub async fn callback<T: DatabasePool + Clone + Debug + Sync + Send + 'static>(
    State(ctx): State<AppContext>,
    session: Session<T>,
    Query(params): Query<AuthParams>,
    headers: HeaderMap,
    Extension(store): Extension<OAuth2ClientStore>,
) -> Result<impl IntoResponse> {
    let oauth_client = store.client("google")?;

    let expected_state = session
        .get::<String>(CSRF_SESSION_KEY)
        .ok_or_else(|| Error::BadRequest("CSRF token not found".to_string()))?;
    if params.state != expected_state {
        return Err(Error::BadRequest("Invalid OAuth2 state".to_string()));
    }

    let token = oauth_client
        .client
        .exchange_code(AuthorizationCode::new(params.code))
        .request_async(&store.token_http_client)
        .await
        .map_err(|error| {
            tracing::error!(error = ?error, "OAuth2 token exchange failed");
            Error::BadRequest("OAuth2 token exchange failed".to_string())
        })?;

    let profile = store
        .http_client
        .get(&oauth_client.profile_url)
        .bearer_auth(token.access_token().secret())
        .send()
        .await
        .map_err(|error| {
            tracing::error!(error = ?error, "Could not fetch OAuth2 profile");
            Error::InternalServerError
        })?
        .json::<OAuth2UserProfile>()
        .await
        .map_err(|error| {
            tracing::error!(error = ?error, "Could not decode OAuth2 profile");
            Error::InternalServerError
        })?;

    let user = users::Model::upsert_with_oauth(&ctx.db, &profile).await?;
    let expires_at = Utc::now()
        + ChronoDuration::seconds(
            token
                .expires_in()
                .map(|duration| duration.as_secs() as i64)
                .unwrap_or(oauth_client.timeout_seconds as i64),
        );
    o_auth2_sessions::Model::upsert_with_oauth2(
        &ctx.db,
        token.access_token().secret(),
        expires_at.naive_utc(),
        &user,
    )
    .await?;

    let mut cookie = Cookie::new(SESSION_COOKIE_NAME, token.access_token().secret().clone());
    cookie.set_path("/");
    cookie.set_http_only(true);
    cookie.set_same_site(SameSite::Lax);
    let jar = PrivateCookieJar::from_headers(&headers, store.key.clone()).add(cookie);

    let protected_url = oauth_client
        .protected_url
        .clone()
        .unwrap_or_else(|| "/api/oauth2/protected".to_string());
    Ok((jar, Redirect::to(&protected_url)))
}

/// Extractor that resolves the authenticated user from the encrypted cookie.
pub struct OAuth2CookieUser(pub users::Model);

impl AsRef<users::Model> for OAuth2CookieUser {
    fn as_ref(&self) -> &users::Model {
        &self.0
    }
}

impl<S> FromRequestParts<S> for OAuth2CookieUser
where
    S: Send + Sync,
    AppContext: FromRef<S>,
{
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> std::result::Result<Self, Self::Rejection> {
        let ctx = AppContext::from_ref(state);
        let Extension(store) = parts
            .extract::<Extension<OAuth2ClientStore>>()
            .await
            .map_err(IntoResponse::into_response)?;

        let jar = PrivateCookieJar::from_headers(&parts.headers, store.key.clone());
        let session_id = jar
            .get(SESSION_COOKIE_NAME)
            .map(|cookie| cookie.value().to_owned())
            .ok_or_else(|| (StatusCode::UNAUTHORIZED, "Unauthorized!").into_response())?;

        let expired = o_auth2_sessions::Model::is_expired(&ctx.db, &session_id)
            .await
            .map_err(|_| (StatusCode::UNAUTHORIZED, "Unauthorized!").into_response())?;
        if expired {
            return Err((StatusCode::UNAUTHORIZED, "Session expired").into_response());
        }

        let user = users::Model::find_by_oauth2_session_id(&ctx.db, &session_id)
            .await
            .map_err(|_| (StatusCode::UNAUTHORIZED, "Unauthorized!").into_response())?;

        Ok(Self(user))
    }
}
