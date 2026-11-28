use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::{routing, Extension, Json, RequestPartsExt, Router};
use axum_extra::headers::authorization::Bearer;
use axum_extra::headers::Authorization;
use axum_extra::TypedHeader;
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::{db, AppContext, Config};

mod auth;
pub(crate) mod bookmark;
mod bookmark_task;
mod chat;
mod rag;
mod search;
mod static_content;

pub use static_content::routes as static_content;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claim {
    pub sub: String,
    pub exp: i64,
    pub user_id: Uuid,
}

async fn health_check_handler(
    Extension(app_context): Extension<AppContext>,
) -> Result<Json<String>> {
    db::run_health_check(&app_context.pool).await?;
    Ok(Json("OK".to_string()))
}

pub fn health_check() -> Router {
    Router::new().route("/health", routing::get(health_check_handler))
}

pub fn routers_v1() -> Router {
    auth::router()
        .merge(bookmark::routes())
        .merge(search::routes())
        .merge(bookmark_task::routes())
        .nest("/rag", rag::routes())
        .nest("/chat", chat::routes())
}

impl<S> FromRequestParts<S> for Claim
where
    S: Send + Sync,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Extension(app_context): Extension<AppContext> =
            Extension::from_request_parts(parts, state)
                .await
                .expect("Bug: AppContext should be added as an Extension");

        let TypedHeader(Authorization(bearer)) = parts
            .extract::<TypedHeader<Authorization<Bearer>>>()
            .await
            .map_err(|_| Error::InvalidToken)?;

        decode_token(&app_context.config, bearer.token())
    }
}

pub(crate) fn decode_token(config: &Config, token: &str) -> Result<Claim> {
    let hmac_key = config.hmac_key.expose_secret();
    let decoder = DecodingKey::from_secret(hmac_key.as_bytes()).map_err(|_| Error::InvalidToken)?;
    decode::<Claim>(token, &decoder, &Validation::default())
        .map(|token_data| token_data.claims)
        .map_err(|_| Error::InvalidToken)
}

fn encode_token(config: &Config, claims: &Claim) -> Result<String> {
    let hmac_key = config.hmac_key.expose_secret();
    let encoder = EncodingKey::from_secret(hmac_key.as_bytes())?;
    let header = Header::default();
    let token = encode(&header, claims, &encoder)?;
    Ok(token)
}

async fn hash_password(password: SecretString) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        match Argon2::default().hash_password(password.expose_secret().as_bytes()) {
            Ok(hash) => Ok(hash.to_string()),
            Err(error) => Err(Error::argon2(error.to_string())),
        }
    })
    .await
    .map_err(|error| Error::argon2(error.to_string()))?
}

async fn verify_password(password: SecretString, password_hash: String) -> Result<()> {
    tokio::task::spawn_blocking(move || -> Result<()> {
        let hash: PasswordHash = PasswordHash::new(&password_hash).map_err(|e| Error::Argon2 {
            details: format!("invalid password hash: {e}"),
        })?;

        Argon2::default()
            .verify_password(password.expose_secret().as_bytes(), &hash)
            .map_err(|e| match e {
                argon2::password_hash::Error::PasswordInvalid => Error::WrongCredentials,
                _ => Error::argon2(format!("failed to verify password hash: {e}")),
            })
    })
    .await
    .map_err(|error| Error::argon2(error.to_string()))?
}
