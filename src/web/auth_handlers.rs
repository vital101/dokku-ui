use actix_session::Session;
use actix_web::{HttpResponse, web};
use askama::Template;
use serde::Deserialize;

use crate::auth::password::{hash_password, verify_login_password};
use crate::auth::proxy::resolve_client_ip;
use crate::domain::login_throttle::{account_key, ip_key};
use crate::domain::{Email, Password};
use crate::error::AppError;
use crate::storage::instance_settings::{InstanceSettingsRepo, SqliteInstanceSettingsRepo};
use crate::storage::login_throttle::{ReserveOutcome, SqliteLoginThrottle};
use crate::storage::users::{SqliteUsersRepo, UsersRepo};
use crate::web::auth_middleware::SESSION_USER_ID;
use crate::web::csrf_form::{CsrfForm, ensure_csrf};
use crate::web::flash::{FlashLevel, FlashMessage, set_flash, take_flash};
use crate::web::render::{redirect, render, see_other};
use crate::web::state::AppState;

#[derive(Template)]
#[template(path = "auth/login.html")]
struct LoginPage<'a> {
    next: &'a str,
    error: Option<&'a str>,
    csrf_token: &'a str,
    banner: Option<&'a str>,
    flash: Option<&'a FlashMessage>,
}

#[derive(Template)]
#[template(path = "auth/setup.html")]
struct SetupPage<'a> {
    error: Option<&'a str>,
    csrf_token: &'a str,
}

#[derive(Deserialize)]
pub struct LoginQuery {
    #[serde(default)]
    next: String,
}

#[derive(Deserialize)]
pub struct LoginForm {
    email: String,
    password: String,
    #[serde(default)]
    next: String,
}

#[derive(Deserialize)]
pub struct SetupForm {
    email: String,
    password: String,
    confirm: String,
}

pub(super) fn safe_next(next: &str) -> String {
    if next.starts_with('/') && !next.starts_with("//") {
        next.to_owned()
    } else {
        "/".to_owned()
    }
}

async fn users_count(state: &AppState) -> Result<i64, AppError> {
    let repo = SqliteUsersRepo::new(state.db.clone());
    repo.count().await.map_err(AppError::Database)
}

async fn login_banner(state: &AppState) -> Option<String> {
    SqliteInstanceSettingsRepo::new(state.db.clone())
        .load()
        .await
        .ok()
        .and_then(|settings| settings.login_banner)
}

pub async fn login_form(
    state: web::Data<AppState>,
    session: Session,
    query: web::Query<LoginQuery>,
) -> Result<HttpResponse, AppError> {
    if session
        .get::<i64>(SESSION_USER_ID)
        .map_err(|err| AppError::Internal(err.to_string()))?
        .is_some()
    {
        return Ok(redirect("/"));
    }
    if users_count(&state).await? == 0 {
        return Ok(redirect("/setup"));
    }
    let csrf_token = ensure_csrf(&session).await?;
    let next = safe_next(&query.next);
    let banner = login_banner(&state).await;
    let flash = take_flash(&session);
    let page = LoginPage {
        next: &next,
        error: None,
        csrf_token: &csrf_token,
        banner: banner.as_deref(),
        flash: flash.as_ref(),
    };
    render(&page)
}

pub async fn login_submit(
    state: web::Data<AppState>,
    session: Session,
    req: actix_web::HttpRequest,
    form: CsrfForm<LoginForm>,
) -> Result<HttpResponse, AppError> {
    let form = form.0;
    let account = account_key(&form.email);
    let peer_ip = req.peer_addr().map(|addr| addr.ip());
    let forwarded_for = req
        .headers()
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok());
    let client_ip = resolve_client_ip(
        peer_ip,
        forwarded_for,
        &state.settings.trusted_client_ip_proxies,
    );
    let ip = client_ip.map(ip_key);
    let now = time::OffsetDateTime::now_utc().unix_timestamp();

    let throttle = SqliteLoginThrottle::new(state.db.clone());
    if let ReserveOutcome::Locked { retry_after_secs } =
        throttle.reserve(&account, ip.as_deref(), now).await?
    {
        tracing::warn!(client_ip = ?client_ip, retry_after_secs, "login attempt throttled");
        let csrf_token = ensure_csrf(&session).await?;
        let next = safe_next(&form.next);
        let banner = login_banner(&state).await;
        let flash = take_flash(&session);
        let message =
            format!("Too many failed login attempts. Try again in {retry_after_secs} seconds.");
        let page = LoginPage {
            next: &next,
            error: Some(&message),
            csrf_token: &csrf_token,
            banner: banner.as_deref(),
            flash: flash.as_ref(),
        };
        let html = page.render()?;
        return Ok(HttpResponse::TooManyRequests()
            .content_type("text/html; charset=utf-8")
            .insert_header(("Retry-After", retry_after_secs.to_string()))
            .body(html));
    }

    let repo = SqliteUsersRepo::new(state.db.clone());
    let user = repo.find_by_email(&form.email).await?;
    let valid = verify_login_password(
        &form.password,
        user.as_ref().map(|user| user.password_hash.as_str()),
    )?;

    let Some(user) = user.filter(|_| valid) else {
        let csrf_token = ensure_csrf(&session).await?;
        let next = safe_next(&form.next);
        let banner = login_banner(&state).await;
        let flash = take_flash(&session);
        let page = LoginPage {
            next: &next,
            error: Some("Invalid email or password"),
            csrf_token: &csrf_token,
            banner: banner.as_deref(),
            flash: flash.as_ref(),
        };
        return render(&page);
    };

    throttle.record_success(&account, ip.as_deref()).await?;
    session.renew();
    session
        .insert(SESSION_USER_ID, user.id)
        .map_err(|err| AppError::Internal(err.to_string()))?;
    let _ = ensure_csrf(&session).await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Welcome back, {}", user.email),
    );
    Ok(see_other(&safe_next(&form.next)))
}

pub async fn logout(session: Session) -> Result<HttpResponse, AppError> {
    session.purge();
    Ok(see_other("/login"))
}

pub async fn setup_form(
    state: web::Data<AppState>,
    session: Session,
) -> Result<HttpResponse, AppError> {
    if users_count(&state).await? > 0 {
        return Ok(redirect("/login"));
    }
    let csrf_token = ensure_csrf(&session).await?;
    let page = SetupPage {
        error: None,
        csrf_token: &csrf_token,
    };
    render(&page)
}

pub async fn setup_submit(
    state: web::Data<AppState>,
    session: Session,
    form: CsrfForm<SetupForm>,
) -> Result<HttpResponse, AppError> {
    if users_count(&state).await? > 0 {
        return Ok(redirect("/login"));
    }

    let form = form.0;
    let email_result = Email::try_from(form.email.as_str());
    let password_result = Password::new(&form.password);
    let mismatch = form.password != form.confirm;

    let message = if email_result.is_err() {
        Some("Enter a valid email address".to_owned())
    } else if let Err(err) = &password_result {
        Some(err.to_string())
    } else if mismatch {
        Some("Passwords do not match".to_owned())
    } else {
        None
    };

    if let Some(message) = message {
        let csrf_token = ensure_csrf(&session).await?;
        let page = SetupPage {
            error: Some(&message),
            csrf_token: &csrf_token,
        };
        return render(&page);
    }

    let email = email_result.expect("validated above");
    let password = password_result.expect("validated above");
    let hash = hash_password(&password)?;
    let repo = SqliteUsersRepo::new(state.db.clone());
    let Some(user) = repo.insert_first_admin(email.as_str(), &hash).await? else {
        return Ok(redirect("/login"));
    };

    session.renew();
    session
        .insert(SESSION_USER_ID, user.id)
        .map_err(|err| AppError::Internal(err.to_string()))?;
    let _ = ensure_csrf(&session).await?;
    set_flash(
        &session,
        FlashLevel::Success,
        "Setup complete. Welcome to Dokku UI!",
    );
    Ok(see_other("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_next_allows_relative_paths() {
        assert_eq!(safe_next("/apps"), "/apps");
        assert_eq!(safe_next("/"), "/");
    }

    #[test]
    fn safe_next_rejects_external_and_protocol_relative() {
        assert_eq!(safe_next("https://evil.example"), "/");
        assert_eq!(safe_next("//evil.example"), "/");
        assert_eq!(safe_next(""), "/");
    }
}
