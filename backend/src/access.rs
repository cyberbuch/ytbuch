//! Потребители и роли. Правата са JSON текст, защото Octo няма тип JSON.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Value};

use crate::auth;
use crate::db::{self, cell_i32_at, cell_str, lit, Db};
use crate::form::{self, auth_sub, db_err};
use crate::identity;
use crate::pagination::{paginate, PageQuery};
use crate::{api_err, AppState, ApiError};

fn user_json(row: &db::Row) -> Value {
    json!({
        "id": cell_i32_at(row, 0),
        "email": cell_str(row, 1),
        "name": cell_str(row, 2),
        "role": cell_str(row, 3),
        "is_active": cell_i32_at(row, 4),
        "is_super_admin": cell_i32_at(row, 5),
        "role_id": cell_i32_at(row, 6),
        "totp_enabled": cell_i32_at(row, 7),
        "created_at": cell_str(row, 8),
    })
}

const USER_SEL: &str = "SELECT id, email, name, role, is_active, is_super_admin, role_id, totp_enabled, created_at FROM users";

async fn user_one(db: &Db, id: i32) -> Result<Value, ApiError> {
    let rows = db
        .query(&format!("{USER_SEL} WHERE id = {id}"))
        .await
        .map_err(db_err)?;
    rows.first()
        .map(user_json)
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "потребителят не е намерен"))
}

async fn super_count(db: &Db) -> Result<i32, ApiError> {
    let rows = db
        .query("SELECT id FROM users WHERE is_super_admin = 1")
        .await
        .map_err(db_err)?;
    Ok(rows.len() as i32)
}

fn perms_text(value: &Value) -> Result<String, ApiError> {
    let list = match value {
        Value::Array(items) => items.clone(),
        Value::String(s) => serde_json::from_str(s).unwrap_or_default(),
        Value::Null => Vec::new(),
        _ => {
            return Err(api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "permissions трябва да е списък",
            ))
        }
    };
    let mut out = Vec::new();
    for item in list {
        let Value::String(s) = item else {
            return Err(api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "permissions трябва да е списък от низове",
            ));
        };
        let t = s.trim();
        if !t.is_empty() {
            out.push(t.to_string());
        }
    }
    Ok(serde_json::to_string(&out).unwrap_or_else(|_| "[]".into()))
}

fn perms_value(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| json!([]))
}

fn role_json(row: &db::Row) -> Value {
    json!({
        "id": cell_i32_at(row, 0),
        "name": cell_str(row, 1),
        "description": cell_str(row, 2),
        "permissions": perms_value(&cell_str(row, 3)),
        "created_at": cell_str(row, 4),
    })
}

pub async fn role_permissions(db: &Db, role_id: i32) -> Result<Vec<Value>, ApiError> {
    if role_id <= 0 {
        return Ok(Vec::new());
    }
    let rows = db
        .query(&format!("SELECT permissions FROM roles WHERE id = {role_id}"))
        .await
        .map_err(db_err)?;
    let Some(row) = rows.first() else {
        return Ok(Vec::new());
    };
    Ok(perms_value(&cell_str(row, 0))
        .as_array()
        .cloned()
        .unwrap_or_default())
}

pub async fn users_index(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    crate::members::require_super_admin(&st, &headers).await?;
    Ok(paginate(users_all(&st.db).await?, &q))
}

/// Всички потребители — за админ панела и списъка.
pub async fn users_all(db: &Db) -> Result<Vec<Value>, ApiError> {
    let rows = db
        .query(&format!("{USER_SEL} ORDER BY name"))
        .await
        .map_err(db_err)?;
    Ok(rows.iter().map(user_json).collect())
}

/// Членствата от заявката: `[{company_id, role_id}]`. Непълните редове и
/// повторенията по фирма се махат.
fn parse_memberships(obj: &serde_json::Map<String, Value>) -> Result<Option<Vec<(i32, i32)>>, ApiError> {
    let Some(raw) = obj.get("memberships") else {
        return Ok(None);
    };
    let Value::Array(items) = raw else {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "memberships трябва да е списък",
        ));
    };
    let mut out: Vec<(i32, i32)> = Vec::new();
    for item in items {
        let Value::Object(m) = item else {
            return Err(api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "memberships трябва да е списък от обекти",
            ));
        };
        let company_id = form::i32_field(m, "company_id")?.unwrap_or(0);
        let role_id = form::i32_field(m, "role_id")?.unwrap_or(0);
        if company_id <= 0 || role_id <= 0 {
            continue;
        }
        if !out.iter().any(|(c, _)| *c == company_id) {
            out.push((company_id, role_id));
        }
    }
    Ok(Some(out))
}

async fn existing_memberships(db: &Db, user_id: i32) -> Result<Vec<(i32, i32)>, ApiError> {
    let rows = db
        .query(&format!(
            "SELECT company_id, role_id FROM user_companies WHERE user_id = {user_id}"
        ))
        .await
        .map_err(db_err)?;
    Ok(rows
        .iter()
        .map(|r| (cell_i32_at(r, 0), cell_i32_at(r, 1)))
        .collect())
}

/// Всеки потребител освен супер администратора трябва да е обвързан с
/// фирма и роля — иначе остава без достъп до нищо.
async fn check_memberships(db: &Db, is_super: i32, list: &[(i32, i32)]) -> Result<(), ApiError> {
    if is_super == 1 {
        return Ok(());
    }
    if list.is_empty() {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "потребителят трябва да е обвързан с поне една фирма и роля",
        ));
    }
    for (company_id, role_id) in list {
        let found = db
            .query(&format!("SELECT id FROM companies WHERE id = {company_id}"))
            .await
            .map_err(db_err)?;
        if found.is_empty() {
            return Err(api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "фирмата не е намерена",
            ));
        }
        let found = db
            .query(&format!("SELECT id FROM roles WHERE id = {role_id}"))
            .await
            .map_err(db_err)?;
        if found.is_empty() {
            return Err(api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "ролята не е намерена",
            ));
        }
    }
    Ok(())
}

/// Наглася членствата: маха фирмите, които ги няма в списъка, и дава
/// останалите. Супер администраторът няма членства.
async fn sync_memberships(db: &Db, user_id: i32, list: &[(i32, i32)]) -> Result<(), ApiError> {
    let wanted: Vec<i32> = list.iter().map(|(c, _)| *c).collect();
    for company_id in crate::members::company_ids_of(db, user_id).await? {
        if !wanted.contains(&company_id) {
            crate::members::revoke(db, user_id, company_id).await?;
        }
    }
    for (company_id, role_id) in list {
        crate::members::grant(db, user_id, *company_id, *role_id).await?;
    }
    Ok(())
}

pub async fn users_create(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    crate::members::require_super_admin(&st, &headers).await?;
    let obj = form::object(&body)?;
    let email = form::required(form::str_field(obj, "email")?, "email")?;
    let email = email.trim().to_string();
    let name = form::required(form::str_field(obj, "name")?, "name")?;
    let password = form::required(form::str_field(obj, "password")?, "password")?;
    if password.chars().count() < 8 {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "паролата трябва да е поне 8 символа",
        ));
    }
    let role = form::str_field(obj, "role")?
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "user".into());
    let is_active = form::flag_field(obj, "is_active")?.unwrap_or(1);
    let is_super = form::flag_field(obj, "is_super_admin")?.unwrap_or(0);
    let role_id = form::i32_field(obj, "role_id")?.unwrap_or(0);
    let memberships = parse_memberships(obj)?.unwrap_or_default();
    check_memberships(&st.db, is_super, &memberships).await?;
    if identity::email_taken(&st.db, &email, 0).await? {
        return Err(api_err(StatusCode::CONFLICT, "имейлът вече се ползва"));
    }
    let id = st.db.next_id("users").await.map_err(db_err)?;
    let hash = auth::hash_new(&password)?;
    st.db
        .exec(&format!(
            "INSERT INTO users (id, email, name, password_hash, role, is_active, is_super_admin, role_id, totp_enabled, created_at) \
             VALUES ({id}, {}, {}, {}, {}, {is_active}, {is_super}, {role_id}, 0, {})",
            lit(&email),
            lit(name.trim()),
            lit(&hash),
            lit(role.trim()),
            lit(&db::now_stamp())
        ))
        .await
        .map_err(db_err)?;
    if let Err(e) = identity::ensure_login(&st.db, id, &email).await {
        let _ = st.db.exec(&format!("DELETE FROM users WHERE id = {id}")).await;
        return Err(e);
    }
    if is_super != 1 {
        if let Err(e) = sync_memberships(&st.db, id, &memberships).await {
            let _ = st.db.exec(&format!("DELETE FROM users WHERE id = {id}")).await;
            return Err(e);
        }
    }
    Ok((StatusCode::CREATED, Json(user_one(&st.db, id).await?)))
}

pub async fn users_update(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    crate::members::require_super_admin(&st, &headers).await?;
    let current = identity::by_id(&st.db, id)
        .await?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "потребителят не е намерен"))?;
    let obj = form::object(&body)?;
    let email = form::str_field(obj, "email")?;
    let name = form::str_field(obj, "name")?;
    let role = form::str_field(obj, "role")?;
    let is_active = form::flag_field(obj, "is_active")?;
    let is_super = form::flag_field(obj, "is_super_admin")?;
    let role_id = form::i32_field(obj, "role_id")?;
    let password = form::str_field(obj, "password")?
        .filter(|s| !s.is_empty());
    if let Some(ref next) = email {
        let next = next.trim();
        if next != current.email && password.is_none() {
            return Err(api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "при смяна на имейл подайте нова парола",
            ));
        }
        if next != current.email && identity::email_taken(&st.db, next, id).await? {
            return Err(api_err(StatusCode::CONFLICT, "имейлът вече се ползва"));
        }
    }
    if let Some(ref pass) = password {
        if pass.chars().count() < 8 {
            return Err(api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "паролата трябва да е поне 8 символа",
            ));
        }
    }
    let next_super = is_super.unwrap_or(current.is_super_admin);
    if current.is_super_admin == 1 && next_super == 0 && super_count(&st.db).await? <= 1 {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "последният супер администратор не може да се махне",
        ));
    }
    let memberships = parse_memberships(obj)?;
    let list = match &memberships {
        Some(list) => list.clone(),
        None => existing_memberships(&st.db, id).await?,
    };
    check_memberships(&st.db, next_super, &list).await?;
    if let Some(v) = name {
        st.db
            .exec(&format!("UPDATE users SET name = {} WHERE id = {id}", lit(v.trim())))
            .await
            .map_err(db_err)?;
    }
    if let Some(v) = role {
        st.db
            .exec(&format!("UPDATE users SET role = {} WHERE id = {id}", lit(v.trim())))
            .await
            .map_err(db_err)?;
    }
    if let Some(v) = is_active {
        st.db
            .exec(&format!("UPDATE users SET is_active = {v} WHERE id = {id}"))
            .await
            .map_err(db_err)?;
    }
    if let Some(v) = is_super {
        st.db
            .exec(&format!("UPDATE users SET is_super_admin = {v} WHERE id = {id}"))
            .await
            .map_err(db_err)?;
    }
    if let Some(v) = role_id {
        st.db
            .exec(&format!("UPDATE users SET role_id = {v} WHERE id = {id}"))
            .await
            .map_err(db_err)?;
    }
    if let Some(pass) = password {
        let mail = email.as_deref().unwrap_or(&current.email).trim();
        identity::set_email(&st.db, id, mail, &pass).await?;
    }
    if memberships.is_some() && next_super != 1 {
        sync_memberships(&st.db, id, &list).await?;
    }
    Ok(Json(user_one(&st.db, id).await?))
}

pub async fn users_delete(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
) -> Result<StatusCode, ApiError> {
    let sub = auth_sub(&st, &headers)?;
    crate::members::require_super_admin(&st, &headers).await?;
    let user = identity::by_id(&st.db, id)
        .await?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "потребителят не е намерен"))?;
    if user.username == sub || user.email == sub {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "не може да изтриете собствения си потребител",
        ));
    }
    if user.is_super_admin == 1 && super_count(&st.db).await? <= 1 {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "последният супер администратор не може да се изтрие",
        ));
    }
    st.db
        .exec(&format!("DELETE FROM user_recovery_codes WHERE user_id = {id}"))
        .await
        .map_err(db_err)?;
    st.db
        .exec(&format!("DELETE FROM password_reset_tokens WHERE user_id = {id}"))
        .await
        .map_err(db_err)?;
    st.db
        .exec(&format!("DELETE FROM user_login WHERE id = {id}"))
        .await
        .map_err(db_err)?;
    st.db
        .exec(&format!("DELETE FROM user_session WHERE id = {id}"))
        .await
        .map_err(db_err)?;
    st.db
        .exec(&format!("DELETE FROM user_companies WHERE user_id = {id}"))
        .await
        .map_err(db_err)?;
    st.db
        .exec(&format!("DELETE FROM users WHERE id = {id}"))
        .await
        .map_err(db_err)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn roles_index(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    crate::members::require_super_admin(&st, &headers).await?;
    Ok(paginate(roles_all(&st.db).await?, &q))
}

/// Всички роли с правата им — за админ панела и списъка.
pub async fn roles_all(db: &Db) -> Result<Vec<Value>, ApiError> {
    let rows = db
        .query("SELECT id, name, description, permissions, created_at FROM roles ORDER BY name")
        .await
        .map_err(db_err)?;
    Ok(rows.iter().map(role_json).collect())
}

async fn role_one(db: &Db, id: i32) -> Result<Value, ApiError> {
    let rows = db
        .query(&format!(
            "SELECT id, name, description, permissions, created_at FROM roles WHERE id = {id}"
        ))
        .await
        .map_err(db_err)?;
    rows.first()
        .map(role_json)
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "ролята не е намерена"))
}

pub async fn roles_create(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    crate::members::require_super_admin(&st, &headers).await?;
    let obj = form::object(&body)?;
    let name = form::required(form::str_field(obj, "name")?, "name")?;
    let description = form::str_field(obj, "description")?.unwrap_or_default();
    let perms = match obj.get("permissions") {
        Some(v) => perms_text(v)?,
        None => "[]".into(),
    };
    let id = st.db.next_id("roles").await.map_err(db_err)?;
    st.db
        .exec(&format!(
            "INSERT INTO roles (id, name, description, permissions, created_at) VALUES ({id}, {}, {}, {}, {})",
            lit(name.trim()),
            lit(description.trim()),
            lit(&perms),
            lit(&db::now_stamp())
        ))
        .await
        .map_err(db_err)?;
    Ok((StatusCode::CREATED, Json(role_one(&st.db, id).await?)))
}

pub async fn roles_update(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    crate::members::require_super_admin(&st, &headers).await?;
    role_one(&st.db, id).await?;
    let obj = form::object(&body)?;
    if let Some(v) = form::str_field(obj, "name")? {
        if v.trim().is_empty() {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "name е задължително"));
        }
        st.db
            .exec(&format!("UPDATE roles SET name = {} WHERE id = {id}", lit(v.trim())))
            .await
            .map_err(db_err)?;
    }
    if let Some(v) = form::str_field(obj, "description")? {
        st.db
            .exec(&format!(
                "UPDATE roles SET description = {} WHERE id = {id}",
                lit(v.trim())
            ))
            .await
            .map_err(db_err)?;
    }
    if let Some(v) = obj.get("permissions") {
        let perms = perms_text(v)?;
        st.db
            .exec(&format!(
                "UPDATE roles SET permissions = {} WHERE id = {id}",
                lit(&perms)
            ))
            .await
            .map_err(db_err)?;
    }
    Ok(Json(role_one(&st.db, id).await?))
}

pub async fn roles_delete(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
) -> Result<StatusCode, ApiError> {
    crate::members::require_super_admin(&st, &headers).await?;
    role_one(&st.db, id).await?;
    st.db
        .exec(&format!("DELETE FROM roles WHERE id = {id}"))
        .await
        .map_err(db_err)?;
    Ok(StatusCode::NO_CONTENT)
}
