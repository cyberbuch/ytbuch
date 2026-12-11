//! Лог за сесиите: кой влиза/излиза, кога и откъде (IP, user-agent).
//! Пази се само последните 20 дни — логът не расте безкрайно.

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;
use serde_json::{json, Value};

use crate::db::{self, cell_i32_at, cell_str, lit, Db};
use crate::form::db_err;
use crate::ApiError;

/// Събитията, които логът пази.
pub const EVENTS: [&str; 7] = [
    "login",
    "logout",
    "login_failed",
    "mfa_required",
    "mfa_failed",
    "locked",
    "sessions_revoked",
];

const RETENTION_DAYS: i64 = 20;

fn cut(value: &str) -> String {
    value.chars().take(255).collect()
}

/// Адресът на клиента: последното добавено в `X-Forwarded-For`, но само
/// когато връзката е от доверен прокси — иначе всеки би си измислил адрес.
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    let peer = peer.map(|p| p.ip());
    if peer.is_some_and(crate::rate_limit::trusted_peer) {
        let forwarded = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|xff| xff.split(',').map(str::trim).rfind(|s| !s.is_empty()))
            .and_then(|s| s.parse::<IpAddr>().ok());
        if let Some(forwarded) = forwarded {
            return forwarded.to_string();
        }
    }
    peer.map(|ip| ip.to_string()).unwrap_or_default()
}

pub fn user_agent(headers: &HeaderMap) -> String {
    headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(cut)
        .unwrap_or_default()
}

/// Записва събитие. Логът не бива да събаря входа — грешката при запис се
/// преглъща, а дългите стойности се отрязват.
pub async fn record(
    db: &Db,
    event: &str,
    login: &str,
    user_id: i32,
    ip: &str,
    agent: &str,
    detail: &str,
) {
    let Ok(id) = db.next_id("login_events").await else {
        return;
    };
    let inserted = db
        .exec(&format!(
            "INSERT INTO login_events (id, user_id, user_login, event, ip, user_agent, detail, created_at) \
             VALUES ({id}, {user_id}, {}, {}, {}, {}, {}, {})",
            lit(&cut(login)),
            lit(event),
            lit(&cut(ip)),
            lit(&cut(agent)),
            lit(&cut(detail)),
            lit(&db::now_stamp())
        ))
        .await;
    if inserted.is_ok() {
        prune(db).await;
    }
}

/// Изтрива събитията, по-стари от 20 дни.
pub async fn prune(db: &Db) {
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(RETENTION_DAYS))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let Ok(rows) = db.query("SELECT id, created_at FROM login_events").await else {
        return;
    };
    let old: Vec<String> = rows
        .iter()
        .filter(|r| cell_str(r, 1) < cutoff)
        .map(|r| cell_i32_at(r, 0).to_string())
        .collect();
    for chunk in old.chunks(100) {
        let ids = chunk.join(",");
        let _ = db
            .exec(&format!("DELETE FROM login_events WHERE id IN ({ids})"))
            .await;
    }
}

/// Списък с филтър по потребител и събитие, най-новите първо.
pub async fn index(db: &Db, user: &str, event: &str) -> Result<Vec<Value>, ApiError> {
    let rows = db
        .query(
            "SELECT id, user_id, user_login, event, ip, user_agent, detail, created_at \
             FROM login_events ORDER BY id DESC",
        )
        .await
        .map_err(db_err)?;
    let user = user.trim().to_lowercase();
    let event = event.trim();
    Ok(rows
        .iter()
        .filter(|r| {
            let login = cell_str(r, 2).to_lowercase();
            (user.is_empty() || login.contains(&user))
                && (event.is_empty() || cell_str(r, 3) == event)
        })
        .map(|r| {
            json!({
                "id": cell_i32_at(r, 0),
                "user_id": cell_i32_at(r, 1),
                "user_login": cell_str(r, 2),
                "event": cell_str(r, 3),
                "ip": cell_str(r, 4),
                "user_agent": cell_str(r, 5),
                "detail": cell_str(r, 6),
                "created_at": cell_str(r, 7),
            })
        })
        .collect())
}
