//! Месечно деклариране на OSS продажбите в дневника за продажбите: документ
//! вид 81, дата последния ден на месеца, контрагент „Население“, без счетоводна
//! статия. Основата е сборът от OSS отчетите и OSS фактурите за месеца и отива
//! в колона 23 → клетка 18. Докато месецът е деклариран, отчетите са заключени.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{cell_i32_at, cell_str, lit, Db};
use crate::dec;
use crate::form::{active_or_one, auth_sub};
use crate::invoice_read;
use crate::oss;
use crate::posting;
use crate::{api_err, AppState, ApiError};

pub(crate) const DOC_TYPE: &str = "oss_declaration";

#[derive(Deserialize, Default)]
pub struct MonthQ {
    pub month: Option<String>,
}

fn month_ok(month: &str) -> Result<(String, String), ApiError> {
    let b = month.as_bytes();
    if month.len() != 7 || b[4] != b'-' || !b[..4].iter().all(|c| c.is_ascii_digit()) || !b[5..].iter().all(|c| c.is_ascii_digit()) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "month трябва да е YYYY-MM"));
    }
    let y: i32 = month[..4].parse().unwrap_or(0);
    let m: u32 = month[5..7].parse().unwrap_or(0);
    if !(1..=12).contains(&m) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалиден месец"));
    }
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let last = chrono::NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалиден месец"))?;
    Ok((format!("{y}-{m:02}-01"), last.format("%Y-%m-%d").to_string()))
}

/// Основата за деклариране: създадени OSS отчети за месеца.
pub(crate) async fn expected_base(db: &Db, company: i32, month: &str) -> Result<i128, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!("SELECT total_base FROM oss_reports WHERE company_id = {company} AND vat_period = {} AND status = 'created'", lit(month)),
    )
    .await?;
    let reports: i128 = rows.iter().map(|r| dec::or0(&cell_str(r, 0))).sum();
    Ok(reports + crate::oss_invoice::month_base(db, company, month).await?)
}

pub(crate) async fn drafts(db: &Db, company: i32, month: &str) -> Result<i64, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!("SELECT id FROM oss_reports WHERE company_id = {company} AND vat_period = {} AND status = 'draft'", lit(month)),
    )
    .await?;
    Ok(rows.len() as i64)
}

async fn declaration(db: &Db, company: i32, month: &str) -> Result<Option<Value>, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!("SELECT id, number, journal_entry_id, total_base, created_at FROM oss_declarations WHERE company_id = {company} AND month = {}", lit(month)),
    )
    .await?;
    Ok(rows.first().map(|r| {
        json!({
            "id": cell_i32_at(r, 0),
            "number": cell_str(r, 1),
            "journal_entry_id": cell_i32_at(r, 2),
            "total_base": cell_str(r, 3),
            "created_at": cell_str(r, 4),
        })
    }))
}

/// Състояние за месеца: декларирано, очаквано, ✓ съвпада / ⚠ не съвпада.
pub(crate) async fn month_status(db: &Db, company: i32, month: &str) -> Result<Value, ApiError> {
    month_ok(month)?;
    let expected = expected_base(db, company, month).await?;
    let drafts = drafts(db, company, month).await?;
    let decl = declaration(db, company, month).await?;
    let declared = decl.as_ref().map(|d| dec::or0(d["total_base"].as_str().unwrap_or("0"))).unwrap_or(0);
    Ok(json!({
        "month": month,
        "enabled": oss::enabled(db, company).await,
        "expected_base": dec::money(expected),
        "drafts": drafts,
        "declaration": decl,
        "declared_base": dec::money(declared),
        "matches": decl.is_some() && declared == expected,
    }))
}

/// Заключени ли са OSS отчетите за месеца (има деклариране в дневника).
pub(crate) async fn locked(db: &Db, company: i32, month: &str) -> Result<bool, ApiError> {
    Ok(declaration(db, company, month).await?.is_some())
}

pub(crate) async fn assert_unlocked(db: &Db, company: i32, month: &str) -> Result<(), ApiError> {
    if locked(db, company, month).await? {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("месец {month} е деклариран в дневника — изтрийте документа за деклариране, за да променяте OSS отчетите"),
        ));
    }
    Ok(())
}

/// Ред в дневника за продажбите (вид 81) за създаден документ за деклариране.
pub(crate) async fn register_line(db: &Db, company: i32, entry_id: i32) -> Result<Option<Value>, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!("SELECT number, total_base FROM oss_declarations WHERE company_id = {company} AND journal_entry_id = {entry_id}"),
    )
    .await?;
    let Some(r) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(json!({
        "number": cell_str(r, 0),
        "base": crate::invoice_money::cents(&cell_str(r, 1)).unwrap_or(0),
    })))
}

pub async fn index(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<MonthQ>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let month = q.month.unwrap_or_default();
    Ok(Json(month_status(&st.db, company, &month).await?))
}

pub async fn create(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    if !oss::enabled(&st.db, company).await {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS режимът в Съюза не е включен в настройките на фирмата"));
    }
    let obj = crate::form::object(&body)?;
    let month = crate::form::required(crate::form::str_field(obj, "month")?, "month")?;
    let (_, last) = month_ok(&month)?;
    crate::periods::assert_open(&st.db, company, &month).await?;
    if declaration(&st.db, company, &month).await?.is_some() {
        return Err(api_err(StatusCode::CONFLICT, "месецът вече е деклариран в дневника — изтрийте документа и го създайте наново"));
    }
    if drafts(&st.db, company, &month).await? > 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "има незавършени OSS чернови за месеца — довършете ги преди деклариране"));
    }
    let base = expected_base(&st.db, company, &month).await?;
    let cp = oss::population(&st, company).await?;
    let cp_name = invoice_read::qry(&st.db, &format!("SELECT name FROM counterparts WHERE id = {cp}"))
        .await?
        .first()
        .map(|r| cell_str(r, 0))
        .unwrap_or_default();
    let number = crate::invoices::next_out(&st, company, "81").await?;
    let desc = format!("OSS продажби за {month} — отчет по чл.119, ал.5 ЗДДС");
    let entry = posting::write_entry(&st.db, company, &last, DOC_TYPE, 0, &number, &desc, cp, &cp_name, &month, &[]).await?;
    invoice_read::exe(&st.db, &format!("UPDATE journal_entries SET vat_type = 'sales' WHERE id = {entry}")).await?;
    let id = invoice_read::nid(&st.db, "oss_declarations").await?;
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO oss_declarations (id, company_id, month, number, journal_entry_id, total_base, created_at) VALUES ({id}, {company}, {}, {}, {entry}, {}, {})",
            lit(&month), lit(&number), lit(&dec::money(base)), lit(&now)
        ),
    )
    .await?;
    Ok(Json(month_status(&st.db, company, &month).await?))
}

pub async fn remove(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<MonthQ>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let month = q.month.unwrap_or_default();
    month_ok(&month)?;
    crate::periods::assert_open(&st.db, company, &month).await?;
    let Some(decl) = declaration(&st.db, company, &month).await? else {
        return Err(api_err(StatusCode::NOT_FOUND, "няма деклариране за този месец"));
    };
    let eid = decl["journal_entry_id"].as_i64().unwrap_or(0) as i32;
    if eid > 0 {
        invoice_read::wipe_journal(&st.db, eid).await?;
    }
    let id = decl["id"].as_i64().unwrap_or(0) as i32;
    invoice_read::exe(&st.db, &format!("DELETE FROM oss_declarations WHERE id = {id}")).await?;
    Ok(Json(month_status(&st.db, company, &month).await?))
}

/// Приключването чака OSS частта: без чернови, с деклариране, което съвпада.
pub(crate) async fn closing_guard(db: &Db, company: i32, month: &str) -> Result<(), ApiError> {
    if !oss::enabled(db, company).await {
        return Ok(());
    }
    month_ok(month)?;
    if drafts(db, company, month).await? > 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("има незавършени OSS чернови за {month}")));
    }
    let expected = expected_base(db, company, month).await?;
    let decl = declaration(db, company, month).await?;
    match decl {
        None => {
            if expected != 0 {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("OSS продажбите за {month} не са декларирани в дневника (вид 81)")));
            }
            Ok(())
        }
        Some(d) => {
            let declared = dec::or0(d["total_base"].as_str().unwrap_or("0"));
            if declared != expected {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("декларираното за {month} не съвпада с OSS отчетите — изтрийте документа и го създайте наново")));
            }
            Ok(())
        }
    }
}