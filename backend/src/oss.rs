//! OSS режим в Съюза (чл.156 ЗДДС). Флагът е в настройките на фирмата
//! (settings.oss_enabled); при включване се създават сметка 4534 „ДДС по OSS
//! режим“ и контрагент „Население“. Чуждото ДДС не участва в българското
//! месечна приключване на ДДС.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde_json::{json, Value};

use crate::db::{cell_i32_at, cell_str, lit, Db};
use crate::form::{active_or_one, auth_sub};
use crate::invoice_read;
use crate::{AppState, ApiError};

pub(crate) const VAT_ACCOUNT: &str = "4534";
pub(crate) const VAT_ACCOUNT_NAME: &str = "ДДС по OSS режим";
pub(crate) const POPULATION: &str = "Население";

fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) == 1,
        Some(Value::String(s)) => s == "1" || s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// „OSS режим в Съюза“ от настройките на фирмата.
pub(crate) async fn enabled(db: &Db, company: i32) -> bool {
    let rows = invoice_read::qry(db, &format!("SELECT settings FROM companies WHERE id = {company}"))
        .await
        .unwrap_or_default();
    let raw = rows.first().map(|r| cell_str(r, 0)).unwrap_or_default();
    let v: Value = serde_json::from_str(&raw).unwrap_or(json!({}));
    truthy(v.get("oss_enabled"))
}

/// Контрагентът „Население“ — създава се при липса.
pub(crate) async fn population(st: &AppState, company: i32) -> Result<i32, ApiError> {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM counterparts WHERE company_id = {company} AND name = {}", lit(POPULATION)),
    )
    .await?;
    if let Some(r) = rows.first() {
        return Ok(cell_i32_at(r, 0));
    }
    let id = invoice_read::nid(&st.db, "counterparts").await?;
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO counterparts (id, company_id, name, counterpart_type, eik, vat_number, \
             address, city, post_code, country, contact_person) \
             VALUES ({id}, {company}, {}, 'company', '999999999', '', '', '', '', 'BG', '')",
            lit(POPULATION)
        ),
    )
    .await?;
    Ok(id)
}

/// Сметка 4534 и контрагент „Население“ за включен режим.
pub(crate) async fn ensure(st: &AppState, company: i32) -> Result<(i32, i32), ApiError> {
    let acc = crate::invoice_post::acct_or_create(st, company, VAT_ACCOUNT, VAT_ACCOUNT_NAME).await?;
    let cp = population(st, company).await?;
    Ok((acc.id, cp))
}

/// Състояние на режима: флаг, сметка, контрагент и какво липсва.
pub async fn status(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let on = enabled(&st.db, company).await;
    let acc = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM accounts WHERE company_id = {company} AND number = {}", lit(VAT_ACCOUNT)),
    )
    .await?;
    let cp = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM counterparts WHERE company_id = {company} AND name = {}", lit(POPULATION)),
    )
    .await?;
    let mut missing: Vec<String> = Vec::new();
    if acc.is_empty() {
        missing.push(format!("сметка {VAT_ACCOUNT} „{VAT_ACCOUNT_NAME}“"));
    }
    if cp.is_empty() {
        missing.push(format!("контрагент „{POPULATION}“"));
    }
    Ok(Json(json!({
        "enabled": on,
        "account_id": acc.first().map(|r| cell_i32_at(r, 0)).unwrap_or(0),
        "account_number": VAT_ACCOUNT,
        "counterpart_id": cp.first().map(|r| cell_i32_at(r, 0)).unwrap_or(0),
        "document_type": "81",
        "missing": missing,
    })))
}
#[derive(serde::Deserialize, Default)]
pub struct MonthQ {
    pub month: Option<String>,
}

/// Допустими тримесечия за корекция на OSS известие (текущото + 3 години назад).
pub async fn quarters(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<MonthQ>) -> Result<Json<Value>, ApiError> {
    active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let month = q.month.unwrap_or_default();
    let items: Vec<Value> = crate::oss_invoice::allowed_quarters(&month)
        .iter()
        .map(|(y, q)| json!({"label": format!("{y}-Q{q}"), "year": y, "quarter": q}))
        .collect();
    Ok(Json(json!({ "items": items })))
}
