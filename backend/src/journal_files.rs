//! Прикачени файлове към записи в дневника. Генерираните PDF-и на протокола
//! по чл.90 (марж) са защитени: не се трият, преименуват или допълват ръчно.

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use base64::Engine;
use serde_json::{json, Value};

use crate::db::{cell_i32_at, cell_str, lit};
use crate::form::{active_or_one, auth_sub};
use crate::invoice_read;
use crate::{api_err, AppState, ApiError};

const MAX: usize = 50 * 1024 * 1024;

async fn company(st: &AppState, headers: &HeaderMap) -> Result<i32, ApiError> {
    let sub = auth_sub(st, headers)?;
    let id = active_or_one(st, &sub).await?;
    if id <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "няма избрана активна фирма"));
    }
    Ok(id)
}

async fn entry_kind(db: &crate::db::Db, company: i32, entry_id: i32) -> Result<String, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!("SELECT document_type FROM journal_entries WHERE id = {entry_id} AND company_id = {company}"),
    )
    .await?;
    rows.first()
        .map(|r| cell_str(r, 0))
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "Записът не е намерен"))
}

fn mime_of(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => Some("application/pdf"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "xls" => Some("application/vnd.ms-excel"),
        "docx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "doc" => Some("application/msword"),
        _ => None,
    }
}

pub async fn list(State(st): State<AppState>, headers: HeaderMap, Path(entry_id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    entry_kind(&st.db, company, entry_id).await?;
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT id, name, mime, size, created_at FROM journal_files WHERE entry_id = {entry_id} ORDER BY id"),
    )
    .await?;
    Ok(Json(json!({ "items": rows.iter().map(|r| json!({
        "id": cell_i32_at(r, 0),
        "name": cell_str(r, 1),
        "mime": cell_str(r, 2),
        "size": cell_i32_at(r, 3),
        "created_at": cell_str(r, 4),
    })).collect::<Vec<_>>() })))
}

pub async fn download(State(st): State<AppState>, headers: HeaderMap, Path((entry_id, fid)): Path<(i32, i32)>) -> Result<Response, ApiError> {
    let company = company(&st, &headers).await?;
    entry_kind(&st.db, company, entry_id).await?;
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT name, mime, path FROM journal_files WHERE id = {fid} AND entry_id = {entry_id}"),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "Файлът не е намерен"));
    };
    let bytes = tokio::fs::read(cell_str(row, 2))
        .await
        .map_err(|_| api_err(StatusCode::NOT_FOUND, "Файлът липсва на диска"))?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, cell_str(row, 1))
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", crate::mfg_files::safe(&cell_str(row, 0))))
        .body(axum::body::Body::from(bytes))
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?)
}

pub async fn upload(State(st): State<AppState>, headers: HeaderMap, Path(entry_id): Path<i32>, Json(body): Json<Value>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let company = company(&st, &headers).await?;
    let kind = entry_kind(&st.db, company, entry_id).await?;
    if kind == "margin_protocol" {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "към протокола по маржа не се прикачат други файлове"));
    }
    let obj = crate::form::object(&body)?;
    let name = crate::form::required(crate::form::str_field(obj, "name")?, "name")?;
    let mime = mime_of(&name).ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "позволени са PDF, JPG, PNG, Excel и Word"))?;
    let data = crate::form::required(crate::form::str_field(obj, "data")?, "data")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.trim())
        .map_err(|_| api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалидно base64 съдържание"))?;
    if bytes.len() > MAX {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "файлът е над 50 MB"));
    }
    let id = invoice_read::nid(&st.db, "journal_files").await?;
    let path = format!("{}/{id}_{}", crate::mfg_files::dir(), crate::mfg_files::safe(&name));
    tokio::fs::create_dir_all(crate::mfg_files::dir())
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO journal_files (id, entry_id, name, mime, size, path, created_at) VALUES ({id}, {entry_id}, {}, {}, {}, {}, {})",
            lit(&name), lit(mime), bytes.len(), lit(&path), lit(&now)
        ),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(json!({"id": id, "name": name, "mime": mime, "size": bytes.len()}))))
}

pub async fn delete(State(st): State<AppState>, headers: HeaderMap, Path((entry_id, fid)): Path<(i32, i32)>) -> Result<StatusCode, ApiError> {
    let company = company(&st, &headers).await?;
    let kind = entry_kind(&st.db, company, entry_id).await?;
    if kind == "margin_protocol" {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "PDF файловете на протокола по маржа не се трият ръчно"));
    }
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT path FROM journal_files WHERE id = {fid} AND entry_id = {entry_id}"),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "Файлът не е намерен"));
    };
    let _ = tokio::fs::remove_file(cell_str(row, 0)).await;
    invoice_read::exe(&st.db, &format!("DELETE FROM journal_files WHERE id = {fid}")).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Прикача генериран PDF към запис (използва се от протокола по маржа).
pub(crate) async fn attach_generated(db: &crate::db::Db, entry_id: i32, name: &str, bytes: &[u8]) -> Result<(), ApiError> {
    let id = invoice_read::nid(db, "journal_files").await?;
    let path = format!("{}/{id}_{}", crate::mfg_files::dir(), crate::mfg_files::safe(name));
    tokio::fs::create_dir_all(crate::mfg_files::dir())
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    tokio::fs::write(&path, bytes)
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    invoice_read::exe(
        db,
        &format!(
            "INSERT INTO journal_files (id, entry_id, name, mime, size, path, created_at) VALUES ({id}, {entry_id}, {}, 'application/pdf', {}, {}, {})",
            lit(name), bytes.len(), lit(&path), lit(&now)
        ),
    )
    .await
}

/// Трие прикачените файлове на запис (при изтриване на протокола).
pub(crate) async fn remove_for_entry(db: &crate::db::Db, entry_id: i32) -> Result<(), ApiError> {
    let rows = invoice_read::qry(db, &format!("SELECT id, path FROM journal_files WHERE entry_id = {entry_id}")).await?;
    for r in &rows {
        let _ = tokio::fs::remove_file(cell_str(r, 1)).await;
        invoice_read::exe(db, &format!("DELETE FROM journal_files WHERE id = {}", cell_i32_at(r, 0))).await?;
    }
    Ok(())
}