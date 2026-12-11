//! Потвърждение на имейл при регистрация. Фирмата чака в `user_signup`,
//! докато потребителят не отвори линка от писмото. Акаунт без ред в
//! `user_signup` се смята за потвърден — така съществуващите потребители
//! не остават заключени.

use std::collections::HashMap;

use axum::http::StatusCode;
use serde_json::Value;

use crate::auth_flow::{mail_ready, raw_token, token_hash};
use crate::companies;
use crate::db::{self, cell_i32_at, cell_str, lit, Db};
use crate::form::db_err;
use crate::identity;
use crate::mail;
use crate::members;
use crate::settings;
use crate::{api_err, ApiError};

/// Линкът за потвърждение е валиден 48 часа.
const CONFIRM_TTL: i64 = 48 * 3600;

pub const BAD_TOKEN: &str = "Невалиден или изтекъл токен. Заявете нов линк.";
pub const CONFIRMED_MSG: &str = "Имейлът е потвърден. Можете да влезете.";
pub const RESEND_MSG: &str =
    "Ако има непотвърдена регистрация с този email, ще получите линк.";

/// Имейлът е потвърден, ако няма ред или `confirmed_at` е попълнен.
pub async fn is_confirmed(db: &Db, user_id: i32) -> Result<bool, ApiError> {
    let rows = db
        .query(&format!(
            "SELECT confirmed_at FROM user_signup WHERE user_id = {user_id}"
        ))
        .await
        .map_err(db_err)?;
    let Some(row) = rows.first() else {
        return Ok(true);
    };
    Ok(!cell_str(row, 0).trim().is_empty())
}

/// Записва чакащата фирма на нова регистрация.
pub async fn save_pending(db: &Db, user_id: i32, company: &Value) -> Result<(), ApiError> {
    let id = db.next_id("user_signup").await.map_err(db_err)?;
    db.exec(&format!(
        "INSERT INTO user_signup (id, user_id, confirmed_at, pending_company) \
         VALUES ({id}, {user_id}, '', {})",
        lit(&company.to_string())
    ))
    .await
    .map_err(db_err)?;
    Ok(())
}

/// Нов токен за потвърждение. Връща суровата стойност — в базата пазим само хеш.
pub async fn issue_token(db: &Db, user_id: i32) -> Result<String, ApiError> {
    let token = raw_token()?;
    let id = db
        .next_id("email_confirmation_tokens")
        .await
        .map_err(db_err)?;
    let exp = chrono::Utc::now().timestamp() + CONFIRM_TTL;
    db.exec(&format!(
        "INSERT INTO email_confirmation_tokens (id, user_id, token_hash, expires_at, used) \
         VALUES ({id}, {user_id}, {}, {exp}, 0)",
        lit(&token_hash(&token))
    ))
    .await
    .map_err(db_err)?;
    Ok(token)
}

/// Потвърждава имейла по токен и създава чакащата фирма.
pub async fn confirm(db: &Db, token: &str) -> Result<i32, ApiError> {
    let rows = db
        .query(&format!(
            "SELECT user_id, expires_at, used FROM email_confirmation_tokens WHERE token_hash = {}",
            lit(&token_hash(token))
        ))
        .await
        .map_err(db_err)?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, BAD_TOKEN));
    };
    let user_id = cell_i32_at(row, 0);
    let exp = cell_i32_at(row, 1) as i64;
    let used = cell_i32_at(row, 2);
    if used == 1 || exp < chrono::Utc::now().timestamp() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, BAD_TOKEN));
    }
    if identity::by_id(db, user_id).await?.is_none() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, BAD_TOKEN));
    }
    // Всички издадени токени за потребителя отпадат.
    db.exec(&format!(
        "UPDATE email_confirmation_tokens SET used = 1 WHERE user_id = {user_id}"
    ))
    .await
    .map_err(db_err)?;
    mark_confirmed(db, user_id).await?;
    Ok(user_id)
}

/// Маркира имейла за потвърден и създава чакащата фирма. Повторно
/// извикване не прави нищо — фирмата вече е създадена.
pub async fn mark_confirmed(db: &Db, user_id: i32) -> Result<(), ApiError> {
    let rows = db
        .query(&format!(
            "SELECT id, confirmed_at, pending_company FROM user_signup WHERE user_id = {user_id}"
        ))
        .await
        .map_err(db_err)?;
    let Some(row) = rows.first() else {
        return Ok(());
    };
    if !cell_str(row, 1).trim().is_empty() {
        return Ok(());
    }
    let row_id = cell_i32_at(row, 0);
    let pending = cell_str(row, 2);
    db.exec(&format!(
        "UPDATE user_signup SET confirmed_at = {} WHERE id = {row_id}",
        lit(&db::now_stamp())
    ))
    .await
    .map_err(db_err)?;
    if pending.trim().is_empty() {
        return Ok(());
    }
    if let Err(e) = provision(db, user_id, &pending).await {
        // Потвърждението остава — потребителят влиза, а фирмата се оправя на ръка.
        tracing::warn!("потвърждение на потребител {user_id}: фирмата не е създадена — {e:?}");
    }
    db.exec(&format!(
        "UPDATE user_signup SET pending_company = '' WHERE id = {row_id}"
    ))
    .await
    .map_err(db_err)?;
    Ok(())
}

/// Създава фирмата от чакащите данни, дава администраторска роля и
/// я прави активна за потребителя.
async fn provision(db: &Db, user_id: i32, pending: &str) -> Result<(), ApiError> {
    let company: Value = serde_json::from_str(pending)
        .map_err(|_| api_err(StatusCode::INTERNAL_SERVER_ERROR, "чакащата фирма е повредена"))?;
    let field = |key: &str| -> String {
        company
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let user = identity::by_id(db, user_id)
        .await?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "потребителят не е намерен"))?;
    let cid = companies::create_for_register(
        db,
        &field("name"),
        &field("eik"),
        &field("vat_number"),
        &field("address"),
        &field("city"),
        &field("email"),
    )
    .await?;
    let admin_role = members::role_id_by_name(db, members::ROLE_ADMIN).await?;
    members::grant(db, user_id, cid, admin_role).await?;
    settings::upsert(db, &companies::active_key(&user.username), &cid.to_string()).await?;
    Ok(())
}

pub fn confirm_link(app_url: &str, token: &str) -> String {
    let base = app_url.trim().trim_end_matches('/');
    format!("{base}/confirm-email?token={token}")
}

/// Изпраща писмото за потвърждение извън заявката.
pub async fn send_confirm_mail(map: HashMap<String, String>, to: String, token: String) {
    let url = map.get("app.url").map(|s| s.trim()).unwrap_or("");
    let link = confirm_link(url, &token);
    let html = format!(
        "<p>Потвърдете имейла си, за да завършите регистрацията в ytbuch.</p>\
         <p><a href=\"{}\">Потвърди имейла</a></p>\
         <p>Линкът е валиден 48 часа.</p>",
        link.replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
    );
    let cfg = settings::smtp_cfg(&map);
    let subject = "Потвърждение на имейл — ytbuch".to_string();
    match tokio::task::spawn_blocking(move || mail::send_html(&cfg, &to, &subject, &html)).await {
        Ok(Ok(())) => {}
        Ok(Err(msg)) => tracing::warn!("confirm mail: {msg}"),
        Err(err) => tracing::warn!("confirm mail task: {err}"),
    }
}

/// Издава нов токен и праща писмо, ако пощата е настроена.
pub async fn send_confirmation(db: &Db, map: &HashMap<String, String>, email: &str, user_id: i32) {
    let token = match issue_token(db, user_id).await {
        Ok(token) => token,
        Err(e) => {
            tracing::warn!("confirm token: {e:?}");
            return;
        }
    };
    if mail_ready(map) {
        tokio::spawn(send_confirm_mail(map.clone(), email.to_string(), token));
    } else {
        tracing::warn!("потвърждение за {email}: пощата не е настроена — писмото не е изпратено");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_link_trims_slash() {
        assert_eq!(
            confirm_link("http://127.0.0.1:3020/", "abc"),
            "http://127.0.0.1:3020/confirm-email?token=abc"
        );
    }
}
