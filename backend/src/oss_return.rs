//! Тримесечна OSS справка-декларация (чл.159 ЗДДС, Приложение 32 ППЗДДС).
//! Части 2А (услуги), 2Б (стоки от България), 3 (корекции на минали тримесечия),
//! 4 (салдо по държави) и 5 (общо за плащане — сборът на положителните салда).
//! Сумите са в EUR по курса за последния ден на тримесечието; корекциите — по
//! курса за края на коригираното тримесечие. „Изготви“ замразява числата.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{cell_i32_at, cell_str, lit, Db};
use crate::dec;
use crate::form::{active_or_one, auth_sub};
use crate::invoice_money;
use crate::invoice_read;
use crate::oss;
use crate::oss_rates;
use crate::{api_err, AppState, ApiError};

#[derive(Deserialize, Default)]
pub struct QuarterQ {
    pub year: Option<String>,
    pub quarter: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct PrintQ {
    pub year: Option<String>,
    pub quarter: Option<String>,
    pub format: Option<String>,
}

fn yq(q: &QuarterQ) -> Result<(i32, i32), ApiError> {
    let year: i32 = q.year.as_deref().unwrap_or("").trim().parse().unwrap_or(0);
    let quarter: i32 = q.quarter.as_deref().unwrap_or("").trim().parse().unwrap_or(0);
    if year < 2000 || !(1..=4).contains(&quarter) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "year и quarter (1–4) са задължителни"));
    }
    Ok((year, quarter))
}

pub(crate) fn quarter_end(year: i32, quarter: i32) -> String {
    let m = quarter * 3;
    let (ny, nm) = if m == 12 { (year + 1, 1) } else { (year, m + 1) };
    chrono::NaiveDate::from_ymd_opt(ny, nm as u32, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| format!("{year}-{m:02}-28"))
}

fn quarter_of(month: &str) -> (i32, i32) {
    let y: i32 = month.get(..4).and_then(|s| s.parse().ok()).unwrap_or(0);
    let m: i32 = month.get(5..7).and_then(|s| s.parse().ok()).unwrap_or(0);
    (y, (m - 1) / 3 + 1)
}

/// „2031-Q4“ → (2031, 4).
fn parse_quarter(raw: &str) -> Option<(i32, i32)> {
    let t = raw.trim().to_ascii_uppercase();
    let (y, q) = t.split_once("-Q")?;
    let year: i32 = y.parse().ok()?;
    let quarter: i32 = q.parse().ok()?;
    if !(1..=4).contains(&quarter) {
        return None;
    }
    Some((year, quarter))
}

struct Supply {
    country: String,
    supply: String,
    /// „2A“, „2B“ или „3“
    part: String,
    currency: String,
    base: i128,
    vat: i128,
    rate_date: String,
    document: String,
}

/// Доставките за тримесечието: OSS отчети и OSS фактури/известия.
async fn collect(db: &Db, company: i32, year: i32, quarter: i32) -> Result<Vec<Supply>, ApiError> {
    let end = quarter_end(year, quarter);
    let mut out = Vec::new();
    let reports = invoice_read::qry(
        db,
        &format!(
            "SELECT id, number, vat_period, correction_of, correction_period FROM oss_reports \
             WHERE company_id = {company} AND status = 'created' ORDER BY id"
        ),
    )
    .await?;
    for r in &reports {
        let period = cell_str(r, 2);
        if quarter_of(&period) != (year, quarter) {
            continue;
        }
        let rid = cell_i32_at(r, 0);
        let number = cell_str(r, 1);
        let mut corrected = String::new();
        let corr_of = cell_i32_at(r, 3);
        if corr_of > 0 {
            let src = invoice_read::qry(db, &format!("SELECT vat_period FROM oss_reports WHERE id = {corr_of}")).await?;
            corrected = src.first().map(|x| cell_str(x, 0)).unwrap_or_default();
        }
        if corrected.is_empty() {
            corrected = cell_str(r, 4);
        }
        let (part, rate_date) = match parse_quarter(&corrected) {
            Some((cy, cq)) if (cy, cq) != (year, quarter) => ("3".to_string(), quarter_end(cy, cq)),
            _ => (String::new(), end.clone()),
        };
        let lines = invoice_read::qry(
            db,
            &format!(
                "SELECT country, supply_kind, currency, base_fx, vat_fx FROM oss_report_lines WHERE report_id = {rid} ORDER BY line_no, id"
            ),
        )
        .await?;
        for l in &lines {
            let supply = cell_str(l, 1);
            let part = if part == "3" { "3".to_string() } else if supply == "services" { "2A".to_string() } else { "2B".to_string() };
            out.push(Supply {
                country: cell_str(l, 0),
                supply,
                part,
                currency: cell_str(l, 2),
                base: dec::or0(&cell_str(l, 3)),
                vat: dec::or0(&cell_str(l, 4)),
                rate_date: rate_date.clone(),
                document: number.clone(),
            });
        }
    }
    let invoices = invoice_read::qry(
        db,
        &format!(
            "SELECT i.id, i.number, i.document_type, i.currency, e.accounting_month, o.country, o.supply_kind, o.quarter \
             FROM invoices i, invoice_oss o, invoice_extra e WHERE i.id = o.id AND i.id = e.id AND i.company_id = {company} \
             AND i.status = 'posted' AND i.direction = 'out' ORDER BY i.id"
        ),
    )
    .await?;
    for r in &invoices {
        let period = cell_str(r, 4);
        if quarter_of(&period) != (year, quarter) {
            continue;
        }
        let id = cell_i32_at(r, 0);
        let dtype = cell_str(r, 2);
        let currency = cell_str(r, 3);
        let country = cell_str(r, 5);
        let supply = cell_str(r, 6);
        let (part, rate_date) = match parse_quarter(&cell_str(r, 7)) {
            Some((cy, cq)) if (cy, cq) != (year, quarter) => ("3".to_string(), quarter_end(cy, cq)),
            _ => (String::new(), end.clone()),
        };
        let part = if part == "3" { "3".to_string() } else if supply == "services" { "2A".to_string() } else { "2B".to_string() };
        let lines = invoice_read::qry(db, &format!("SELECT net_amount, vat_amount FROM invoice_lines WHERE invoice_id = {id} ORDER BY id")).await?;
        let mut base = 0i128;
        let mut vat = 0i128;
        for l in &lines {
            base += dec::or0(&invoice_money::amount_for_doc(&dtype, &cell_str(l, 0)));
            vat += dec::or0(&invoice_money::amount_for_doc(&dtype, &cell_str(l, 1)));
        }
        out.push(Supply {
            country,
            supply,
            part,
            currency,
            base,
            vat,
            rate_date,
            document: cell_str(r, 1),
        });
    }
    Ok(out)
}

/// Справката: редове по държава/вид/част, салда по държави и общо за плащане.
pub(crate) async fn compute(db: &Db, company: i32, year: i32, quarter: i32) -> Result<Value, ApiError> {
    let supplies = collect(db, company, year, quarter).await?;
    let mut rows: Vec<Value> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for s in &supplies {
        let (rate, _) = match crate::rates::cross_rate(db, &s.currency, "EUR", &s.rate_date).await {
            Ok(v) => v,
            Err(e) => {
                missing.push(format!("{} към {} — {}", s.currency, s.rate_date, e.1 .0["detail"].as_str().unwrap_or("?")));
                continue;
            }
        };
        let fx = dec::or0(&rate);
        let base = dec::or0(&dec::money(dec::mul(s.base, fx).unwrap_or(0)));
        let vat = dec::or0(&dec::money(dec::mul(s.vat, fx).unwrap_or(0)));
        let found = rows.iter_mut().find(|r| {
            r["country"].as_str() == Some(s.country.as_str())
                && r["part"].as_str() == Some(s.part.as_str())
                && r["supply_kind"].as_str() == Some(s.supply.as_str())
        });
        match found {
            Some(r) => {
                for (k, v) in [("base_eur", base), ("vat_eur", vat)] {
                    let cur = dec::or0(r[k].as_str().unwrap_or("0"));
                    r[k] = json!(dec::money(cur + v));
                }
                let docs = r["documents"].as_array().cloned().unwrap_or_default();
                if !docs.iter().any(|d| d.as_str() == Some(s.document.as_str())) {
                    r["documents"] = json!(docs.iter().cloned().chain(std::iter::once(json!(s.document))).collect::<Vec<_>>());
                }
            }
            None => rows.push(json!({
                "country": s.country,
                "country_name": oss_rates::find(&s.country).map(|c| c.name).unwrap_or(""),
                "supply_kind": s.supply,
                "part": s.part,
                "base_eur": dec::money(base),
                "vat_eur": dec::money(vat),
                "fx_rate": dec::text(fx, 6),
                "rate_date": s.rate_date,
                "documents": [s.document],
            })),
        }
    }
    if !missing.is_empty() {
        missing.sort();
        missing.dedup();
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("няма курс за {}", missing.join(", "))));
    }
    let mut balances: Vec<Value> = Vec::new();
    for r in &rows {
        let country = r["country"].as_str().unwrap_or("");
        let vat = dec::or0(r["vat_eur"].as_str().unwrap_or("0"));
        match balances.iter_mut().find(|b| b["country"].as_str() == Some(country)) {
            Some(b) => {
                let cur = dec::or0(b["vat_eur"].as_str().unwrap_or("0"));
                b["vat_eur"] = json!(dec::money(cur + vat));
            }
            None => balances.push(json!({
                "country": country,
                "country_name": r["country_name"],
                "vat_eur": dec::money(vat),
            })),
        }
    }
    let payable: i128 = balances
        .iter()
        .map(|b| dec::or0(b["vat_eur"].as_str().unwrap_or("0")))
        .filter(|v| *v > 0)
        .sum();
    let part = |p: &str| rows.iter().filter(|r| r["part"].as_str() == Some(p)).cloned().collect::<Vec<_>>();
    Ok(json!({
        "year": year,
        "quarter": quarter,
        "label": format!("{year}-Q{quarter}"),
        "quarter_end": quarter_end(year, quarter),
        "rows": rows,
        "part2a": part("2A"),
        "part2b": part("2B"),
        "part3": part("3"),
        "balances": balances,
        "total_payable": dec::money(payable),
    }))
}

async fn stored(db: &Db, company: i32, year: i32, quarter: i32) -> Result<Option<Value>, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT id, status, data, total_payable, submitted_at, incoming_number, created_at, updated_at \
             FROM oss_returns WHERE company_id = {company} AND year = {year} AND quarter = {quarter}"
        ),
    )
    .await?;
    Ok(rows.first().map(|r| {
        json!({
            "id": cell_i32_at(r, 0),
            "status": cell_str(r, 1),
            "data": serde_json::from_str::<Value>(&cell_str(r, 2)).unwrap_or(json!({})),
            "total_payable": cell_str(r, 3),
            "submitted_at": cell_str(r, 4),
            "incoming_number": cell_str(r, 5),
            "created_at": cell_str(r, 6),
            "updated_at": cell_str(r, 7),
        })
    }))
}

/// Състояние на справката: замразени числа, актуални, stale и напомняне.
pub(crate) async fn status(db: &Db, company: i32, year: i32, quarter: i32) -> Result<Value, ApiError> {
    let current = compute(db, company, year, quarter).await?;
    let saved = stored(db, company, year, quarter).await?;
    let stale = match &saved {
        Some(s) => s["data"]["rows"] != current["rows"] || s["data"]["total_payable"] != current["total_payable"],
        None => false,
    };
    let submitted = saved.as_ref().map(|s| s["status"].as_str() == Some("submitted")).unwrap_or(false);
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let (ty, tq) = quarter_of(&today[..7]);
    let next = if quarter == 4 { (year + 1, 1) } else { (year, quarter + 1) };
    let reminder = if (ty, tq) == next && !submitted {
        format!("Подайте OSS справката за {year}-Q{quarter} до {}", deadline(year, quarter))
    } else {
        String::new()
    };
    Ok(json!({
        "year": year,
        "quarter": quarter,
        "label": format!("{year}-Q{quarter}"),
        "enabled": oss::enabled(db, company).await,
        "current": current,
        "saved": saved,
        "stale": stale,
        "submitted": submitted,
        "deadline": deadline(year, quarter),
        "reminder": reminder,
    }))
}

/// Срок: краят на месеца след тримесечието.
fn deadline(year: i32, quarter: i32) -> String {
    let m = quarter * 3 + 1;
    let (y, m) = if m > 12 { (year + 1, m - 12) } else { (year, m) };
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    chrono::NaiveDate::from_ymd_opt(ny, nm as u32, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| format!("{y}-{m:02}-28"))
}

pub async fn index(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<QuarterQ>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let (year, quarter) = yq(&q)?;
    Ok(Json(status(&st.db, company, year, quarter).await?))
}

/// „Изготви справката“ — замразява числата.
pub async fn prepare(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    if !oss::enabled(&st.db, company).await {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS режимът в Съюза не е включен в настройките на фирмата"));
    }
    let obj = crate::form::object(&body)?;
    let year: i32 = crate::form::i32_field(obj, "year")?.unwrap_or(0);
    let quarter: i32 = crate::form::i32_field(obj, "quarter")?.unwrap_or(0);
    if year < 2000 || !(1..=4).contains(&quarter) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "year и quarter (1–4) са задължителни"));
    }
    let data = compute(&st.db, company, year, quarter).await?;
    let payable = data["total_payable"].as_str().unwrap_or("0.00").to_string();
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let existing = stored(&st.db, company, year, quarter).await?;
    match existing {
        Some(s) => {
            if s["status"].as_str() == Some("submitted") {
                return Err(api_err(StatusCode::CONFLICT, "справката е отбелязана като подадена — първо отменете подаването"));
            }
            let id = s["id"].as_i64().unwrap_or(0);
            invoice_read::exe(
                &st.db,
                &format!(
                    "UPDATE oss_returns SET data = {}, total_payable = {}, status = 'final', updated_at = {} WHERE id = {id}",
                    lit(&data.to_string()), lit(&payable), lit(&now)
                ),
            )
            .await?;
        }
        None => {
            let id = invoice_read::nid(&st.db, "oss_returns").await?;
            invoice_read::exe(
                &st.db,
                &format!(
                    "INSERT INTO oss_returns (id, company_id, year, quarter, status, data, total_payable, submitted_at, incoming_number, created_at, updated_at) \
                     VALUES ({id}, {company}, {year}, {quarter}, 'final', {}, {}, '', '', {}, {})",
                    lit(&data.to_string()), lit(&payable), lit(&now), lit(&now)
                ),
            )
            .await?;
        }
    }
    Ok(Json(status(&st.db, company, year, quarter).await?))
}

pub async fn submit(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let obj = crate::form::object(&body)?;
    let year: i32 = crate::form::i32_field(obj, "year")?.unwrap_or(0);
    let quarter: i32 = crate::form::i32_field(obj, "quarter")?.unwrap_or(0);
    let Some(s) = stored(&st.db, company, year, quarter).await? else {
        return Err(api_err(StatusCode::NOT_FOUND, "няма изготвена справка за това тримесечие"));
    };
    let stt = status(&st.db, company, year, quarter).await?;
    if stt["stale"].as_bool().unwrap_or(false) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "числата са се променили — изгответе справката наново преди подаване"));
    }
    let submitted_at = crate::form::str_field(obj, "submitted_at")?.unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());
    let incoming = crate::form::str_field(obj, "incoming_number")?.unwrap_or_default();
    let id = s["id"].as_i64().unwrap_or(0);
    invoice_read::exe(
        &st.db,
        &format!(
            "UPDATE oss_returns SET status = 'submitted', submitted_at = {}, incoming_number = {} WHERE id = {id}",
            lit(&submitted_at), lit(&incoming)
        ),
    )
    .await?;
    Ok(Json(status(&st.db, company, year, quarter).await?))
}

pub async fn unsubmit(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let obj = crate::form::object(&body)?;
    let year: i32 = crate::form::i32_field(obj, "year")?.unwrap_or(0);
    let quarter: i32 = crate::form::i32_field(obj, "quarter")?.unwrap_or(0);
    let Some(s) = stored(&st.db, company, year, quarter).await? else {
        return Err(api_err(StatusCode::NOT_FOUND, "няма справка за това тримесечие"));
    };
    let id = s["id"].as_i64().unwrap_or(0);
    invoice_read::exe(
        &st.db,
        &format!("UPDATE oss_returns SET status = 'final', submitted_at = '', incoming_number = '' WHERE id = {id}"),
    )
    .await?;
    Ok(Json(status(&st.db, company, year, quarter).await?))
}

pub async fn remove(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<QuarterQ>) -> Result<StatusCode, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let (year, quarter) = yq(&q)?;
    let Some(s) = stored(&st.db, company, year, quarter).await? else {
        return Err(api_err(StatusCode::NOT_FOUND, "няма справка за това тримесечие"));
    };
    if s["status"].as_str() == Some("submitted") {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "подадена справка не се трие — отменете подаването"));
    }
    let id = s["id"].as_i64().unwrap_or(0);
    invoice_read::exe(&st.db, &format!("DELETE FROM oss_returns WHERE id = {id}")).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Списък на тримесечията за годината (за справката „OSS доставки“).
pub async fn list(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<QuarterQ>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let year: i32 = q.year.as_deref().unwrap_or("").trim().parse().unwrap_or(0);
    if year < 2000 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "year е задължителен"));
    }
    let mut items = Vec::new();
    for quarter in 1..=4 {
        let s = status(&st.db, company, year, quarter).await?;
        let saved = &s["saved"];
        items.push(json!({
            "year": year,
            "quarter": quarter,
            "label": format!("{year}-Q{quarter}"),
            "deadline": deadline(year, quarter),
            "status": if saved.is_null() { json!("none") } else { saved["status"].clone() },
            "stale": s["stale"],
            "total_payable": if saved.is_null() { json!("") } else { saved["total_payable"].clone() },
            "submitted_at": if saved.is_null() { json!("") } else { saved["submitted_at"].clone() },
            "incoming_number": if saved.is_null() { json!("") } else { saved["incoming_number"].clone() },
            "in_progress": !s["current"]["rows"].as_array().map(|a| a.is_empty()).unwrap_or(true) && saved.is_null(),
        }));
    }
    Ok(Json(json!({ "year": year, "items": items })))
}

pub async fn print(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<PrintQ>) -> Result<axum::response::Response, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let qq = QuarterQ { year: q.year.clone(), quarter: q.quarter.clone() };
    let (year, quarter) = yq(&qq)?;
    let s = status(&st.db, company, year, quarter).await?;
    let frozen = !s["saved"].is_null() && !s["stale"].as_bool().unwrap_or(false);
    let data = if frozen { s["saved"]["data"].clone() } else { s["current"].clone() };
    let co = invoice_read::qry(&st.db, &format!("SELECT name, eik, vat_number FROM companies WHERE id = {company}")).await?;
    let (cname, ceik, cvat) = match co.first() {
        Some(c) => (cell_str(c, 0), cell_str(c, 1), cell_str(c, 2)),
        None => (String::new(), String::new(), String::new()),
    };
    let mut blocks = vec![
        crate::report::Block::Head(format!("{cname} · ЕИК {ceik} · {cvat}")),
        crate::report::Block::Head(format!("OSS справка-декларация {} (чл.159 ЗДДС)", data["label"].as_str().unwrap_or(""))),
    ];
    if !frozen {
        blocks.push(crate::report::Block::Head("НЕОКОНЧАТЕЛНА".into()));
    }
    blocks.push(crate::report::Block::Line(format!("Срок за подаване: {} · сумите са в EUR", s["deadline"].as_str().unwrap_or(""))));
    for (title, key) in [("Част 2А — услуги", "part2a"), ("Част 2Б — стоки, изпратени от България", "part2b"), ("Част 3 — корекции на минали тримесечия", "part3")] {
        blocks.push(crate::report::Block::Head(title.into()));
        let mut t = vec![vec!["Държава".into(), "Основа (EUR)".into(), "ДДС (EUR)".into(), "Курс".into(), "Дата на курса".into()]];
        for r in data[key].as_array().unwrap_or(&Vec::new()) {
            t.push(vec![
                format!("{} {}", r["country"].as_str().unwrap_or(""), r["country_name"].as_str().unwrap_or("")),
                r["base_eur"].as_str().unwrap_or("0.00").to_string(),
                r["vat_eur"].as_str().unwrap_or("0.00").to_string(),
                r["fx_rate"].as_str().unwrap_or("").to_string(),
                r["rate_date"].as_str().unwrap_or("").to_string(),
            ]);
        }
        if t.len() == 1 {
            t.push(vec!["няма доставки".into(), "0.00".into(), "0.00".into(), String::new(), String::new()]);
        }
        blocks.push(crate::report::Block::Table(t));
    }
    blocks.push(crate::report::Block::Head("Част 4 — салдо по държави".into()));
    let mut t = vec![vec!["Държава".into(), "ДДС (EUR)".into()]];
    for b in data["balances"].as_array().unwrap_or(&Vec::new()) {
        t.push(vec![
            format!("{} {}", b["country"].as_str().unwrap_or(""), b["country_name"].as_str().unwrap_or("")),
            b["vat_eur"].as_str().unwrap_or("0.00").to_string(),
        ]);
    }
    blocks.push(crate::report::Block::Table(t));
    blocks.push(crate::report::Block::Totals(vec![vec![
        "Част 5 — общо за плащане (EUR)".into(),
        data["total_payable"].as_str().unwrap_or("0.00").to_string(),
    ]]));
    blocks.push(crate::report::Block::Line("Отрицателно салдо в една държава не се прихваща с положително в друга. Справката се въвежда ръчно в портала на НАП.".into()));
    let format = q.format.unwrap_or_else(|| "pdf".into());
    let bytes = crate::print_sheet::render(&blocks, &format)?;
    let filename = format!("oss-deklaracia-{}-Q{}.{}", year, quarter, format);
    Ok(crate::print_sheet::attachment(bytes, crate::print_sheet::mime(&format), &filename))
}

/// Последният месец на тримесечието се заключва само с актуална изготвена
/// справка или отбелязана като подадена.
pub(crate) async fn closing_guard(db: &Db, company: i32, month: &str) -> Result<(), ApiError> {
    if !oss::enabled(db, company).await {
        return Ok(());
    }
    let m: i32 = month.get(5..7).and_then(|s| s.parse().ok()).unwrap_or(0);
    if m % 3 != 0 {
        return Ok(());
    }
    let (year, quarter) = quarter_of(month);
    let s = status(db, company, year, quarter).await?;
    if s["saved"].is_null() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("OSS справката за {year}-Q{quarter} не е изготвена")));
    }
    if s["stale"].as_bool().unwrap_or(false) && !s["submitted"].as_bool().unwrap_or(false) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("числата в OSS справката за {year}-Q{quarter} са се променили — изгответе я наново")));
    }
    Ok(())
}