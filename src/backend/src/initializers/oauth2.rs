use async_trait::async_trait;
use axum::{Extension, Router as AxumRouter};
use loco_rs::prelude::*;

use crate::common::oauth2::{OAuth2ClientStore, OAuth2Config};

pub struct OAuth2StoreInitializer;

#[async_trait]
impl Initializer for OAuth2StoreInitializer {
    fn name(&self) -> String {
        "oauth2-store".to_string()
    }

    async fn after_routes(&self, router: AxumRouter, ctx: &AppContext) -> Result<AxumRouter> {
        let settings = ctx
            .config
            .settings
            .clone()
            .ok_or_else(|| Error::Message("Settings config not configured".to_string()))?;

        let oauth2_value = settings
            .get("oauth2")
            .ok_or_else(|| Error::Message("OAuth2 config not found".to_string()))?
            .clone();

        let oauth2_config: OAuth2Config =
            serde_json::from_value(oauth2_value).map_err(|error| {
                tracing::error!(error = ?error, "Could not convert oauth2 config");
                Error::Message("Could not convert oauth2 config".to_string())
            })?;

        let oauth2_store = OAuth2ClientStore::new(oauth2_config)?;

        Ok(router.layer(Extension(oauth2_store)))
    }
}
