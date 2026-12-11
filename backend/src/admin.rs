//! Админ панел: матрица потребители × фирми × роли, лог за сесиите и
//! прекратяване на сесии. Само за супер администратор.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::Extension;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{cell_i32_at, cell_str};
use crate::form::db_err;
use crate::login_log;
use crate::members;
use crate::pagination::{paginate, PageQuery};
use crate::{access, api_err, identity, AppState, ApiError};

/// Потребителите с членствата им, ролите и фирмите — за матрицата.
pub async fn access_pack(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    members::require_super_admin(&st, &headers).await?;
    let mut users = Vec::new();
    for mut user in access::users_all(&st.db).await? {
        let id = user.get("id").and_then(Value::as_i64).unwrap_or(0) as i32;
        let memberships = members::memberships_of(&st.db, id).await?;
        if let Some(map) = user.as_object_mut() {
            map.insert("memberships".into(), json!(memberships));
        }
        users.push(user);
    }
    let companies = st
        .db
        .query("SELECT id, name FROM companies ORDER BY name")
        .await
        .map_err(db_err)?;
    Ok(Json(json!({
        "users": users,
        "roles": access::roles_all(&st.db).await?,
        "companies": companies
            .iter()
            .map(|r| json!({ "id": cell_i32_at(r, 0), "name": cell_str(r, 1) }))
            .collect::<Vec<_>>(),
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct EventQuery {
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub event: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub offset: Option<u32>,
}

/// Логът за влизания и излизания, най-новите първо.
pub async fn login_events(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<EventQuery>,
) -> Result<Json<Value>, ApiError> {
    members::require_super_admin(&st, &headers).await?;
    let items = login_log::index(
        &st.db,
        q.user.as_deref().unwrap_or_default(),
        q.event.as_deref().unwrap_or_default(),
    )
    .await?;
    let page = PageQuery {
        limit: q.limit,
        offset: q.offset,
    };
    Ok(paginate(items, &page))
}

/// Прекратява сесиите на потребител — версията на сесията расте и
/// издадените токени отпадат.
pub async fn revoke_sessions(
    State(st): State<AppState>,
    headers: HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Path(id): Path<i32>,
) -> Result<Json<Value>, ApiError> {
    members::require_super_admin(&st, &headers).await?;
    let user = identity::by_id(&st.db, id)
        .await?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "потребителят не е намерен"))?;
    let ver = identity::bump_version(&st.db, id).await?;
    login_log::record(
        &st.db,
        "sessions_revoked",
        &user.username,
        id,
        &login_log::client_ip(&headers, peer.map(|p| p.0.0)),
        &login_log::user_agent(&headers),
        "от администратор",
    )
    .await;
    Ok(Json(json!({ "ok": true, "session_version": ver })))
}
