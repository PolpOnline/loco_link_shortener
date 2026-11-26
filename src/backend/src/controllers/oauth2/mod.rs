use axum::routing::get;
use axum_session::SessionNullPool;
use loco_rs::prelude::*;

use crate::common::oauth2::{authorization_url, callback};

mod protected;

pub fn routes() -> Routes {
    Routes::new()
        .prefix("api/oauth2")
        .add("/google", get(authorization_url::<SessionNullPool>))
        .add("/google/callback", get(callback::<SessionNullPool>))
        .add("/protected", get(protected::protected))
}
