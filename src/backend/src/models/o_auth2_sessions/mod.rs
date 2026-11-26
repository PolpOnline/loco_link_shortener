use chrono::{NaiveDateTime, Utc};
use loco_rs::{
    model::{ModelError, ModelResult},
    prelude::*,
};
use sea_orm::{ActiveValue, TransactionTrait};

use crate::models::_entities::{o_auth2_sessions, users};

impl o_auth2_sessions::Model {
    /// Returns whether the OAuth2 session with the given id is expired.
    pub async fn is_expired(db: &DatabaseConnection, session_id: &str) -> ModelResult<bool> {
        let session = o_auth2_sessions::Entity::find()
            .filter(o_auth2_sessions::Column::SessionId.eq(session_id))
            .one(db)
            .await?
            .ok_or(ModelError::EntityNotFound)?;

        Ok(session.expires_at < Utc::now().naive_utc())
    }

    /// Inserts or refreshes the OAuth2 session for a user.
    pub async fn upsert_with_oauth2(
        db: &DatabaseConnection,
        session_id: &str,
        expires_at: NaiveDateTime,
        user: &users::Model,
    ) -> ModelResult<Self> {
        let txn = db.begin().await?;

        let session = match o_auth2_sessions::Entity::find()
            .filter(o_auth2_sessions::Column::UserId.eq(user.id))
            .one(&txn)
            .await?
        {
            Some(session) => {
                let mut session: o_auth2_sessions::ActiveModel = session.into();
                session.session_id = ActiveValue::set(session_id.to_string());
                session.expires_at = ActiveValue::set(expires_at);
                session.updated_at = ActiveValue::set(Utc::now().naive_utc());
                session.update(&txn).await?
            }
            None => {
                o_auth2_sessions::ActiveModel {
                    session_id: ActiveValue::set(session_id.to_string()),
                    expires_at: ActiveValue::set(expires_at),
                    user_id: ActiveValue::set(user.id),
                    ..Default::default()
                }
                .insert(&txn)
                .await?
            }
        };

        txn.commit().await?;
        Ok(session)
    }
}
