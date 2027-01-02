use std::collections::HashMap;
use std::collections::hash_map::Entry;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum_extra::extract::cookie::{Cookie, PrivateCookieJar};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use time::Duration;
use tokio::sync::{Mutex, RwLock};
use tokio::task::spawn_blocking;
use tracing::instrument;

use crate::context::AppState;
use crate::error::Error;
use crate::recipes::handle_db_error;

#[derive(Debug)]
pub struct NoPermission(pub Option<String>);
#[derive(Debug)]
pub struct WritePermission(#[allow(unused)] pub String);

trait PermissionCheck: Sized {
    fn from_user(user: Option<String>) -> Option<Self>;
}

impl PermissionCheck for NoPermission {
    fn from_user(user: Option<String>) -> Option<Self> {
        Some(Self(user))
    }
}

impl PermissionCheck for WritePermission {
    fn from_user(user: Option<String>) -> Option<Self> {
        user.map(Self)
    }
}

#[derive(Debug)]
pub struct Authenticated<P = NoPermission>(pub P);

const SESSION_COOKIE: &str = "recipes-session";
const SESSION_DURATION: Duration = Duration::days(30);

#[derive(Debug, Serialize, Deserialize)]
struct SessionPayload {
    u: String,
    v: u32,
}

fn read_session(jar: &PrivateCookieJar) -> Option<SessionPayload> {
    let cookie = jar.get(SESSION_COOKIE)?;
    serde_json::from_str(cookie.value()).ok()
}

fn session_cookie(payload: &SessionPayload) -> Cookie<'static> {
    let value = serde_json::to_string(payload).expect("serialize session");
    let mut cookie = Cookie::new(SESSION_COOKIE, value);
    cookie.set_path("/");
    cookie.set_http_only(true);
    cookie.set_secure(true);
    cookie.set_same_site(::cookie::SameSite::Strict);
    cookie.set_max_age(SESSION_DURATION);
    cookie
}

pub fn apply_session(
    jar: PrivateCookieJar,
    user_id: String,
    token_version: u32,
) -> PrivateCookieJar {
    let payload = SessionPayload {
        u: user_id,
        v: token_version,
    };
    jar.add(session_cookie(&payload))
}

async fn user_from_jar(jar: &PrivateCookieJar, state: &AppState) -> Option<String> {
    let payload = read_session(jar)?;
    state
        .0
        .users
        .check_authenticated(&payload.u, payload.v)
        .await
        .map(|()| payload.u)
        .ok()
}

impl<T> FromRequestParts<AppState> for Authenticated<T>
where
    T: PermissionCheck + Send + Sync + 'static,
{
    type Rejection = Error;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let jar = PrivateCookieJar::from_headers(&parts.headers, state.0.cookie_key.clone());
        let user = user_from_jar(&jar, state).await;
        T::from_user(user)
            .map(Authenticated)
            .ok_or(Error::Unauthorized)
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct User {
    password: String,
    locked: bool,
    version: u32,
}

struct Write {
    login: String,
    user: User,
}

struct Io(SqlitePool);

impl Io {
    fn prepare(login: String, user: User) -> Write {
        Write { login, user }
    }

    async fn write(
        &mut self,
        Write {
            login,
            user:
                User {
                    password,
                    locked,
                    version,
                },
        }: &Write,
    ) -> Result<(), Error> {
        sqlx::query!(
            "INSERT INTO users (login, password, locked, version) VALUES ($1, $2, $3, $4)",
            login,
            password,
            locked,
            version
        )
        .execute(&self.0)
        .await
        .map(|_| ())
        .map_err(handle_db_error)
    }
}

#[instrument(level = "debug", skip(password))]
async fn bcrypt_hash(password: impl AsRef<[u8]> + Send + 'static, bcrypt_cost: u32) -> String {
    spawn_blocking(move || bcrypt::hash(password, bcrypt_cost))
        .await
        .unwrap()
        .expect("bcrypt failed")
}

#[instrument(level = "debug", skip(password))]
async fn bcrypt_verify(password: impl AsRef<[u8]> + Send + 'static, password_hash: String) -> bool {
    spawn_blocking(move || bcrypt::verify(password, &password_hash))
        .await
        .unwrap()
        .expect("bcrypt failed")
}

pub struct Users {
    index: RwLock<HashMap<String, User>>,
    io: Mutex<Io>,
}

impl Users {
    pub async fn new(pool: SqlitePool) -> Users {
        let rows = sqlx::query!("SELECT login, password, locked, version FROM users")
            .fetch_all(&pool)
            .await
            .expect("Failed to get users from database");
        let users = rows
            .into_iter()
            .map(|row| {
                (
                    row.login,
                    User {
                        password: row.password,
                        locked: row.locked,
                        version: row.version.try_into().expect("version must fit into u32"),
                    },
                )
            })
            .collect();
        Users {
            index: RwLock::new(users),
            io: Mutex::new(Io(pool)),
        }
    }
}

impl Users {
    #[instrument(skip(self, password), err)]
    pub async fn register(&self, login: String, password: String) -> Result<(), Error> {
        if login.chars().count() < 4 {
            return Err(Error::UserNameTooShort);
        }
        if password.chars().count() < 8 {
            return Err(Error::PasswordTooShort);
        }
        let hash = bcrypt_hash(password, bcrypt::DEFAULT_COST).await;
        let mut io = self.io.lock().await;
        let mut users = self.index.write().await;
        match users.entry(login) {
            Entry::Occupied(_) => Err(Error::AlreadyExists),
            Entry::Vacant(e) => {
                let user = User {
                    password: hash,
                    locked: true,
                    version: 0,
                };
                let id = e.key().clone();
                let write = Io::prepare(id, user.clone());
                e.insert(user.clone());
                drop(users);
                io.write(&write).await
            }
        }
    }

    /// Returns token version on successful login.
    #[instrument(skip(self, password), err)]
    pub async fn login(&self, login: String, password: String) -> Result<(String, u32), Error> {
        let users = self.index.read().await;
        let (hash, version) = users
            .get(&login)
            .filter(|u| !u.locked)
            .map(|u| (u.password.clone(), u.version))
            .ok_or(Error::Unauthorized)?;
        let valid = bcrypt_verify(password, hash).await;
        valid.then_some(()).ok_or(Error::Unauthorized)?;
        Ok((login, version))
    }

    #[instrument(skip(self), err)]
    pub async fn invalidate_sessions(&self, login: String) -> Result<u32, Error> {
        let mut io = self.io.lock().await;
        let (write, version) = {
            let mut users = self.index.write().await;
            let user = users.get_mut(&login).ok_or(Error::NotFound)?;
            user.version += 1;
            let version = user.version;
            (Io::prepare(login, user.clone()), version)
        };

        io.write(&write).await?;
        Ok(version)
    }

    #[instrument(level = "debug", skip(self))]
    pub async fn check_authenticated(&self, login: &str, token_version: u32) -> Result<(), Error> {
        let users = self.index.read().await;
        users
            .get(login)
            .filter(|u| !u.locked && u.version == token_version)
            .map(|_| ())
            .ok_or(Error::Unauthorized)
    }
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request, StatusCode, header};
    use sqlx::SqlitePool;
    use tower::ServiceExt;

    use super::Io;
    use crate::auth::User;
    use crate::routes::tests::app;
    use crate::setup_tracing;

    #[sqlx::test]
    async fn test_auth_flow(pool: SqlitePool) {
        setup_tracing();

        let mut io = Io(pool.clone());
        io.write(&Io::prepare(
            "admin".into(),
            User {
                password: "$2b$12$fiOB4W76YQyTGzCr8eu6..1SRhxU1r38lD/acXwyUh5Vo0Oxz2ewm".into(),
                locked: false,
                version: 0,
            },
        ))
        .await
        .unwrap();

        let app = app(pool).await;

        let req = Request::builder()
            .uri("/login")
            .method(Method::GET)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        assert!(!body.contains("admin"));

        let req = Request::builder()
            .uri("/login")
            .method(Method::POST)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("user=admin&password=adminadmin"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);

        let set_cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .expect("expecting set cookie header")
            .to_str()
            .unwrap();
        let cookie_pair = set_cookie.split(';').next().unwrap();

        let req = Request::builder()
            .uri("/login")
            .method(Method::GET)
            .header(header::COOKIE, cookie_pair)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        assert!(body.contains("admin"));
    }
}
