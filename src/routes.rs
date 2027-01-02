use std::collections::HashMap;

use axum::Form;
use axum::extract::{Path, State};
use axum::response::{Html, Redirect};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tera::context;
use tower_sessions::Session;
use tracing::instrument;

use crate::auth::{
    Authenticated, NoPermission, SESSION_TOKEN_VERSION_KEY, SESSION_USER_KEY, WritePermission,
};
use crate::context::AppState;
use crate::error::Error;
use crate::id::to_id_string;
use crate::recipe::{RawRecipe, bake_string};

async fn page_home(
    State(AppState(ctx)): State<AppState>,
    _: Authenticated<NoPermission>,
) -> Html<String> {
    let context = {
        let recipes: HashMap<String, Value> = ctx
            .recipes
            .list()
            .await
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    json!({
                        "name": v.name.clone(),
                        "categories": v.categories.iter().cloned().map(Value::String).collect::<Vec<_>>(),
                    }),
                )
            })
            .collect();
        context!(
            base_url => "",
            recipes => &recipes
        )
    };

    let rendered = ctx.templates.read().await.render("home.html", &context);
    Html(rendered)
}

async fn page_login(
    State(AppState(ctx)): State<AppState>,
    Authenticated(NoPermission(user)): Authenticated<NoPermission>,
) -> Html<String> {
    let context = context!(
        base_url => "",
        user => &user.as_ref().map_or(Value::Null, |u| Value::String(bake_string(u))),
    );

    let rendered = ctx.templates.read().await.render("login.html", &context);
    Html(rendered)
}

#[instrument(skip(ctx))]
async fn page_recipe(
    State(AppState(ctx)): State<AppState>,
    Path(id): Path<String>,
    _: Authenticated<NoPermission>,
) -> Result<Html<String>, Error> {
    let context = {
        let id = id.to_lowercase();
        let recipe = ctx.recipes.get(&id).await?;
        let mut context = context!(
            base_url => "",
            id => &id,
        );
        context.insert_value("recipe", tera::Value::from_serializable(&recipe.bake()));
        context
    };

    let rendered = ctx
        .templates
        .read()
        .await
        .render("recipe-page.html", &context);
    Ok(Html(rendered))
}

async fn page_create(
    State(AppState(ctx)): State<AppState>,
    _: Authenticated<NoPermission>,
) -> Html<String> {
    let context = context!(
        base_url => "",
    );
    let rendered = ctx
        .templates
        .read()
        .await
        .render("edit-recipe-page.html", &context);
    Html(rendered)
}

#[instrument(skip(ctx, u), fields(user=u.0.0))]
async fn page_edit(
    State(AppState(ctx)): State<AppState>,
    Path(id): Path<String>,
    u: Authenticated<NoPermission>,
) -> Result<Html<String>, Error> {
    let id = id.to_lowercase();
    let recipe = ctx.recipes.get(&id).await?;
    let context = {
        let mut context = context!(
            base_url => "",
            id => &id,
        );
        context.insert_value("recipe", tera::Value::from_serializable(&recipe));
        context
    };
    let rendered = ctx
        .templates
        .read()
        .await
        .render("edit-recipe-page.html", &context);
    Ok(Html(rendered))
}

#[instrument(skip(ctx, recipe, u), fields(name=%recipe.name, user=u.0.0))]
async fn create(
    State(AppState(ctx)): State<AppState>,
    u: Authenticated<WritePermission>,
    Json(mut recipe): Json<RawRecipe>,
) -> Result<Redirect, Error> {
    recipe.clean();
    let id = to_id_string(&recipe.name);
    if id.is_empty() {
        return Err(Error::EmptyId);
    }
    let url = format!("/recipe/{id}");
    ctx.recipes.create(id, recipe).await?;
    Ok(Redirect::to(&url))
}

#[instrument(skip(ctx, recipe, u), fields(name=%recipe.name, user=u.0.0))]
async fn edit(
    State(AppState(ctx)): State<AppState>,
    u: Authenticated<WritePermission>,
    Path(id): Path<String>,
    Json(mut recipe): Json<RawRecipe>,
) -> Result<Redirect, Error> {
    recipe.clean();
    let new_id = to_id_string(&recipe.name);
    if new_id.is_empty() {
        return Err(Error::EmptyId);
    }
    let url = format!("/recipe/{new_id}");
    ctx.recipes.replace(&id, new_id, recipe).await?;
    Ok(Redirect::to(&url))
}

#[instrument(skip(ctx, u), fields(user=u.0.0))]
async fn delete(
    State(AppState(ctx)): State<AppState>,
    u: Authenticated<WritePermission>,
    Path(id): Path<String>,
) -> Result<Redirect, Error> {
    ctx.recipes.delete(&id).await?;
    Ok(Redirect::to("/"))
}

#[derive(Deserialize)]
struct LoginForm {
    user: String,
    password: String,
}

#[instrument(skip(ctx, password))]
async fn register(
    State(AppState(ctx)): State<AppState>,
    Form(LoginForm { user, password }): Form<LoginForm>,
) -> Result<Redirect, Error> {
    ctx.users.register(user, password).await?;
    Ok(Redirect::to("/"))
}

#[instrument(skip(ctx, session, password))]
async fn login(
    State(AppState(ctx)): State<AppState>,
    session: Session,
    Form(LoginForm { user, password }): Form<LoginForm>,
) -> Result<Redirect, Error> {
    let (login, version) = ctx.users.login(user, password).await?;
    session.cycle_id().await.map_err(|_| Error::Internal)?;
    session
        .insert(SESSION_USER_KEY, login)
        .await
        .map_err(|_| Error::Internal)?;
    session
        .insert(SESSION_TOKEN_VERSION_KEY, version)
        .await
        .map_err(|_| Error::Internal)?;
    Ok(Redirect::to("/"))
}

#[instrument(skip(ctx, session))]
async fn invalidate_sessions(
    State(AppState(ctx)): State<AppState>,
    session: Session,
    u: Authenticated<WritePermission>,
) -> Result<Redirect, Error> {
    let version = ctx.users.invalidate_sessions(u.0.0.clone()).await?;
    session
        .insert(SESSION_TOKEN_VERSION_KEY, version)
        .await
        .map_err(|_| Error::Internal)?;
    Ok(Redirect::to("/"))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(page_home))
        .route("/login", get(page_login))
        .route("/recipe/{recipe}", get(page_recipe))
        .route("/create", get(page_create).post(create))
        .route("/edit/{recipe}", get(page_edit).post(edit))
        .route("/delete/{recipe}", post(delete))
        .route("/register", post(register))
        .route("/login", post(login))
        .route("/invalidate-sessions", post(invalidate_sessions))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use sqlx::SqlitePool;
    use tokio::sync::RwLock;
    use tower::ServiceExt;

    use crate::auth::Users;
    use crate::context::{AppState, Context};
    use crate::recipe::RawRecipe;
    use crate::recipes::{Recipes, RecipesIo};
    use crate::sessions::session_layer;
    use crate::templates::Templates;

    use super::router;

    pub(crate) async fn make_app_state(pool: SqlitePool) -> AppState {
        let recipes = Recipes::new(pool.clone()).await;
        let users = Users::new(pool).await;
        let templates = RwLock::new(Templates::load_directory(PathBuf::from("templates/")).await);
        AppState(Arc::new(Context {
            templates,
            recipes,
            users,
        }))
    }

    pub(crate) async fn app(pool: SqlitePool) -> Router {
        router()
            .layer(session_layer(&[0; 64]))
            .with_state(make_app_state(pool).await)
    }

    async fn get_page(app: &mut Router, uri: &str) {
        let req = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert!(
            resp.status().is_success(),
            "GET {uri} failed: {}",
            resp.status()
        );
    }

    pub(crate) async fn mock_db(pool: &SqlitePool) {
        let io = RecipesIo::new(pool.clone());
        let write = RecipesIo::prepare_write(
            "test-1",
            &RawRecipe {
                name: "Test 1".into(),
                description: String::new(),
                ..Default::default()
            },
        );
        io.write(&write).await.unwrap();
    }

    #[sqlx::test]
    async fn test_home_page(pool: SqlitePool) {
        mock_db(&pool).await;
        let mut app = app(pool).await;
        get_page(&mut app, "/").await;
    }

    #[sqlx::test]
    async fn test_home_login(pool: SqlitePool) {
        mock_db(&pool).await;
        let mut app = app(pool).await;
        get_page(&mut app, "/login").await;
    }

    #[sqlx::test]
    async fn test_create_page(pool: SqlitePool) {
        mock_db(&pool).await;
        let mut app = app(pool).await;
        get_page(&mut app, "/create").await;
    }

    #[sqlx::test]
    async fn test_recipe_page(pool: SqlitePool) {
        mock_db(&pool).await;
        let mut app = app(pool).await;
        get_page(&mut app, "/recipe/test-1").await;
    }

    #[sqlx::test]
    async fn test_edit_page(pool: SqlitePool) {
        mock_db(&pool).await;
        let mut app = app(pool).await;
        get_page(&mut app, "/edit/test-1").await;
    }
}
