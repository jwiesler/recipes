use time::Duration;
use tower_sessions_cookie_store::{
    CookieSessionConfig, CookieSessionManagerLayer, Expiry, Key, PrivateCookie, SameSite,
};

const COOKIE_NAME: &str = "recipes-session";
const SESSION_DURATION: Duration = Duration::hours(30 * 24);

// Session cookie and lifecycle settings matching the previous actix-session
// middleware setup: encrypted private cookie, 30-day sliding TTL on activity.
#[must_use]
pub fn session_layer(cookies_key: &[u8]) -> CookieSessionManagerLayer<PrivateCookie> {
    let config = CookieSessionConfig::default()
        .with_name(COOKIE_NAME)
        .with_http_only(true)
        .with_secure(true)
        .with_same_site(SameSite::Strict)
        .with_expiry(Expiry::OnInactivity(SESSION_DURATION))
        .with_always_save(true);
    CookieSessionManagerLayer::private(Key::from(cookies_key)).with_config(config)
}
