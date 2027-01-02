#![deny(rust_2018_idioms, nonstandard_style)]
#![warn(future_incompatible)]
#![warn(clippy::pedantic)]
#![allow(clippy::module_name_repetitions)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::FromRef;
use axum_extra::extract::cookie::Key;
use config::Environment;
use notify::{EventKind, RecursiveMode, Watcher};
use serde::Deserialize;
use sqlx::sqlite::SqlitePoolOptions;
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tower_http::compression::CompressionLayer;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;
use tracing::info;
use tracing::metadata::LevelFilter;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::FmtSpan;

use crate::auth::Users;
use crate::context::{AppState, Context};
use crate::recipes::Recipes;
use crate::templates::Templates;

mod auth;
mod context;
mod error;
mod id;
mod recipe;
mod recipes;
mod routes;
mod templates;
mod unit;

pub(crate) fn setup_tracing() {
    tracing_subscriber::fmt()
        .with_span_events(FmtSpan::NEW | FmtSpan::CLOSE)
        .with_env_filter(
            EnvFilter::builder()
                .with_default_directive(LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .init();
}

#[derive(Deserialize)]
struct Config {
    address: String,
    cookies_key: String,
}

impl Config {
    fn load(path: PathBuf) -> Result<Config, config::ConfigError> {
        let config = config::Config::builder()
            .add_source(config::File::from(path))
            .add_source(Environment::with_prefix("RECIPES"))
            .build()?;

        config.try_deserialize()
    }
}

impl FromRef<AppState> for Key {
    fn from_ref(state: &AppState) -> Self {
        state.0.cookie_key.clone()
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    setup_tracing();
    let Config {
        address,
        cookies_key,
    } = Config::load("Recipes.toml".into()).unwrap();

    let url = std::env::var("DATABASE_URL").expect("set DATABASE_URL");
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .expect("connect to database");
    let recipes = Recipes::new(pool.clone()).await;
    let templates = RwLock::new(Templates::load_directory(PathBuf::from("templates/")).await);
    let users = Users::new(pool).await;
    let context: AppState = AppState(Arc::new(Context {
        templates,
        recipes,
        users,
        cookie_key: Key::from(cookies_key.as_bytes()),
    }));

    let _watcher = {
        let (rx, mut tx) = tokio::sync::watch::channel(());

        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
                Ok(e) => {
                    let is_interesting = matches!(
                        e.kind,
                        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_)
                    );
                    if is_interesting {
                        let _ = rx.send(());
                    }
                }
                Err(e) => info!("watch error: {:?}", e),
            })
            .unwrap();

        watcher
            .watch(Path::new("templates"), RecursiveMode::Recursive)
            .unwrap();

        let context = context.clone();
        tokio::spawn(async move {
            while let Ok(()) = tx.changed().await {
                tokio::time::sleep(Duration::from_millis(200)).await;
                tx.mark_unchanged();
                info!("Reloading templates");
                let templates = Templates::load_directory(PathBuf::from("templates/")).await;
                *context.0.templates.write().await = templates;
            }
        });

        watcher
    };

    let app = Router::new()
        .nest_service("/static", ServeDir::new("./static"))
        .merge(routes::router())
        .fallback(|| async { (axum::http::StatusCode::NOT_FOUND, "not-found") })
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        .with_state(context);

    info!("Connecting to {}", address);
    let listener = TcpListener::bind(&address).await?;
    axum::serve(listener, app).await
}
