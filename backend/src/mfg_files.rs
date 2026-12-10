//! Прикачени файлове към производство (PDF/JPG/PNG/Excel/Word, до 50 MB).
//! Съдържанието е на диск в /uploads (volume), метаданните в базата.
//! Файлът се маха само оттук — генерираната контировка не се редактира ръчно.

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

/// В контейнера е volume-ът /uploads; на хоста (тестове) се сочи с env.
pub(crate) fn dir() -> String {
    std::env::var("YTBUCH_UPLOAD_DIR").unwrap_or_else(|_| "/uploads".into())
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

pub(crate) fn safe(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

async fn company(st: &AppState, headers: &HeaderMap) -> Result<i32, ApiError> {
    let sub = auth_sub(st, headers)?;
    let id = active_or_one(st, &sub).await?;
    if id <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "няма избрана активна фирма"));
    }
    Ok(id)
}

async fn order_exists(st: &AppState, order_id: i32, company: i32) -> Result<(), ApiError> {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM production_orders WHERE id = {order_id} AND company_id = {company}"),
    )
    .await?;
    if rows.is_empty() {
        return Err(api_err(StatusCode::NOT_FOUND, "Поръчката не е намерена"));
    }
    Ok(())
}

pub async fn upload(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(order_id): Path<i32>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let company = company(&st, &headers).await?;
    order_exists(&st, order_id, company).await?;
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
    let dup = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM production_files WHERE order_id = {order_id} AND name = {}", lit(&name)),
    )
    .await?;
    if !dup.is_empty() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "вече има файл с това име"));
    }
    let id = invoice_read::nid(&st.db, "production_files").await?;
    let path = format!("{}/{id}_{}", dir(), safe(&name));
    tokio::fs::create_dir_all(dir())
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("няма достъп до {}: {e}", dir())))?;
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("записът не мина: {e}")))?;
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO production_files (id, order_id, name, mime, size, path, created_at) \
             VALUES ({id}, {order_id}, {}, {}, {}, {}, {})",
            lit(&name), lit(mime), bytes.len(), lit(&path), lit(&now)
        ),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(json!({"id": id, "name": name, "mime": mime, "size": bytes.len(), "created_at": now}))))
}

pub async fn list(State(st): State<AppState>, headers: HeaderMap, Path(order_id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    order_exists(&st, order_id, company).await?;
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT id, name, mime, size, created_at FROM production_files WHERE order_id = {order_id} ORDER BY id"),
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

async fn file_row(st: &AppState, order_id: i32, fid: i32, company: i32) -> Result<(String, String, String), ApiError> {
    order_exists(st, order_id, company).await?;
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT name, mime, path FROM production_files WHERE id = {fid} AND order_id = {order_id}"),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "Файлът не е намерен"));
    };
    Ok((cell_str(row, 0), cell_str(row, 1), cell_str(row, 2)))
}

pub async fn download(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path((order_id, fid)): Path<(i32, i32)>,
) -> Result<Response, ApiError> {
    let company = company(&st, &headers).await?;
    let (name, mime, path) = file_row(&st, order_id, fid, company).await?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| api_err(StatusCode::NOT_FOUND, "Файлът липсва на диска"))?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", safe(&name)))
        .body(axum::body::Body::from(bytes))
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?)
}

pub async fn delete(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path((order_id, fid)): Path<(i32, i32)>,
) -> Result<StatusCode, ApiError> {
    let company = company(&st, &headers).await?;
    let (_, _, path) = file_row(&st, order_id, fid, company).await?;
    let _ = tokio::fs::remove_file(&path).await;
    invoice_read::exe(&st.db, &format!("DELETE FROM production_files WHERE id = {fid}")).await?;
    Ok(StatusCode::NO_CONTENT)
}