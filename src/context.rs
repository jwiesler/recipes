use std::sync::Arc;

use axum_extra::extract::cookie::Key;
use tokio::sync::RwLock;

use crate::auth::Users;
use crate::recipes::Recipes;
use crate::templates::Templates;

pub struct Context {
    pub templates: RwLock<Templates>,
    pub recipes: Recipes,
    pub users: Users,
    pub cookie_key: Key,
}

#[derive(Clone)]
pub struct AppState(pub Arc<Context>);
