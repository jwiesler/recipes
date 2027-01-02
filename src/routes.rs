use std::collections::HashMap;

use axum::Form;
use axum::extract::{Path, State};
use axum::response::{Html, Redirect};
use axum::routing::{get, post};
use axum::{Json, Router};
use axum_extra::extract::cookie::PrivateCookieJar;
use serde::Deserialize;
use serde_json::{Value, json};
use tera::context;
use tracing::instrument;

use crate::auth::{self, Authenticated, NoPermission, WritePermission};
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

#[instrument(skip(ctx, jar, password))]
async fn login(
    State(AppState(ctx)): State<AppState>,
    jar: PrivateCookieJar,
    Form(LoginForm { user, password }): Form<LoginForm>,
) -> Result<(PrivateCookieJar, Redirect), Error> {
    let (login, version) = ctx.users.login(user, password).await?;
    let jar = auth::apply_session(jar, login, version);
    Ok((jar, Redirect::to("/")))
}

#[instrument(skip(ctx, jar))]
async fn invalidate_sessions(
    State(AppState(ctx)): State<AppState>,
    jar: PrivateCookieJar,
    u: Authenticated<WritePermission>,
) -> Result<(PrivateCookieJar, Redirect), Error> {
    let version = ctx.users.invalidate_sessions(u.0.0.clone()).await?;
    let jar = auth::apply_session(jar, u.0.0, version);
    Ok((jar, Redirect::to("/")))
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
