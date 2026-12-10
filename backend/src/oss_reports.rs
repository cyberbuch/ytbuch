//! OSS отчети за доставки по чл.119, ал.5 ЗДДС (режим „В Съюза“).
//! Чернова → преглед („всичко или нищо“) → създаване: Дт 411 / Кт 70x / Кт 4534.
//! Номерът е OSS-дд.мм.гггг, втори отчет за деня „/2“. Оригиналната валута се
//! пази заедно с еврото — регистърът по чл.159г иска и двете.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::Datelike;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::db::{cell_i32_at, cell_str, lit, Db};
use crate::dec;
use crate::form::{self, active_or_one, auth_sub};
use crate::invoice_read;
use crate::oss;
use crate::oss_rates;
use crate::posting::{self, Side};
use crate::stock_journal;
use crate::{api_err, AppState, ApiError};

const DOC_TYPE: &str = "oss_report";
const REVENUE: &[&str] = &["701", "702", "703", "706", "709"];

#[derive(Deserialize, Default)]
pub struct MonthQ {
    pub month: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct FormatQ {
    pub format: Option<String>,
}

#[derive(Clone)]
struct Line {
    account: String,
    product_id: i32,
    country: String,
    supply: String,
    rate_kind: String,
    rate: i128,
    gross: i128,
    currency: String,
    delivery_date: String,
    fx: i128,
    quantity: String,
    order_no: String,
    description: String,
    base_fx: i128,
    vat_fx: i128,
    gross_eur: i128,
    base_eur: i128,
    vat_eur: i128,
}

fn month_ok(month: &str) -> Result<(), ApiError> {
    let b = month.as_bytes();
    if month.len() != 7 || b[4] != b'-' || !b[..4].iter().all(|c| c.is_ascii_digit()) || !b[5..].iter().all(|c| c.is_ascii_digit()) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "month трябва да е YYYY-MM"));
    }
    Ok(())
}

fn date_ok(date: &str) -> bool {
    let b = date.as_bytes();
    date.len() == 10 && b[4] == b'-' && b[7] == b'-' && chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
}

/// Дата на доставка: празна = датата на отчета, „5“ = 5-о число на месеца,
/// извън месеца се поправя до най-близката допустима.
fn delivery_date(raw: &str, report_date: &str) -> String {
    let month = &report_date[..7];
    let t = raw.trim();
    if t.is_empty() {
        return report_date.to_string();
    }
    if t.chars().all(|c| c.is_ascii_digit()) && t.len() <= 2 {
        let day: u32 = t.parse().unwrap_or(1);
        let last = last_day(month);
        return format!("{month}-{:02}", day.clamp(1, last));
    }
    if !date_ok(t) {
        return report_date.to_string();
    }
    if &t[..7] == month {
        return t.to_string();
    }
    if t < month {
        format!("{month}-01")
    } else {
        format!("{month}-{:02}", last_day(month))
    }
}

fn last_day(month: &str) -> u32 {
    let y: i32 = month[..4].parse().unwrap_or(2026);
    let m: u32 = month[5..7].parse().unwrap_or(1);
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    chrono::NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(28)
}

fn text_of(obj: &Map<String, Value>, key: &str) -> String {
    form::str_field(obj, key).ok().flatten().unwrap_or_default().trim().to_string()
}

/// Редовете на отчета. `strict` връща грешките за преглед/създаване;
/// черновата се записва и незавършена.
async fn parse_lines(db: &Db, rows: &[Value], report_date: &str, strict: bool) -> Result<(Vec<Line>, Vec<Value>), ApiError> {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let n = i + 1;
        let Some(obj) = r.as_object() else {
            errors.push(json!({"line": n, "message": "редът не е обект"}));
            continue;
        };
        let mut err = |m: String| errors.push(json!({"line": n, "message": m}));
        let account = text_of(obj, "account_number");
        let account = if account.is_empty() { "702".to_string() } else { account };
        if !REVENUE.contains(&account.as_str()) {
            err(format!("сметката трябва да е 701, 702, 703, 706 или 709"));
        }
        let country = text_of(obj, "country").to_ascii_uppercase();
        let co = oss_rates::find(&country);
        if co.is_none() {
            err(format!("непозната държава „{country}“"));
        }
        let supply = {
            let s = text_of(obj, "supply_kind");
            if s.is_empty() { "goods".to_string() } else { s }
        };
        if supply != "goods" && supply != "services" {
            err("видът доставка е стоки или услуги".into());
        }
        if co.map(|c| c.goods_only).unwrap_or(false) && supply == "services" {
            err("за Северна Ирландия се отчитат само стоки".into());
        }
        let rate_kind = {
            let s = text_of(obj, "rate_kind");
            if s.is_empty() { "standard".to_string() } else { s }
        };
        if rate_kind != "standard" && rate_kind != "reduced" {
            err("видът ставка е стандартна или намалена".into());
        }
        let rate_raw = {
            let s = text_of(obj, "rate");
            if s.is_empty() { oss_rates::suggest_rate(&country, &rate_kind).to_string() } else { s }
        };
        let rate = dec::or0(&rate_raw);
        if rate <= 0 {
            err("ставката трябва да е положителна".into());
        }
        let gross_raw = text_of(obj, "gross");
        let gross = match dec::parse(&gross_raw) {
            Some(v) => v,
            None => {
                err(format!("невалидна сума с ДДС „{gross_raw}“"));
                0
            }
        };
        let currency = {
            let s = text_of(obj, "currency").to_ascii_uppercase();
            if s.is_empty() { co.map(|c| c.currency).unwrap_or("EUR").to_string() } else { s }
        };
        if currency.len() != 3 || !currency.chars().all(|c| c.is_ascii_alphabetic()) {
            err(format!("невалидна валута „{currency}“"));
        }
        let delivery_date = delivery_date(&text_of(obj, "delivery_date"), report_date);
        let fx_raw = text_of(obj, "fx_rate");
        let fx = if fx_raw.is_empty() {
            match crate::rates::cross_rate(db, &currency, "EUR", &delivery_date).await {
                Ok((r, _)) => dec::or0(&r),
                Err(_) => {
                    if strict {
                        err(format!("няма курс за {currency} към {delivery_date}"));
                    }
                    0
                }
            }
        } else {
            dec::or0(&fx_raw)
        };
        if fx <= 0 && strict {
            err("курсът трябва да е положителен".into());
        }
        let base_fx_raw = dec::div(dec::mul(gross, dec::or0("100")).unwrap_or(0), dec::add(dec::or0("100"), rate).unwrap_or(0)).unwrap_or(0);
        let base_fx = dec::or0(&dec::money(base_fx_raw));
        let vat_fx = dec::sub(gross, base_fx).unwrap_or(0);
        let gross_eur = dec::or0(&dec::money(dec::mul(gross, fx).unwrap_or(0)));
        let base_eur = dec::or0(&dec::money(dec::mul(base_fx, fx).unwrap_or(0)));
        let vat_eur = dec::sub(gross_eur, base_eur).unwrap_or(0);
        out.push(Line {
            account,
            product_id: form::i32_field(obj, "product_id").ok().flatten().unwrap_or(0),
            country,
            supply,
            rate_kind,
            rate,
            gross,
            currency,
            delivery_date,
            fx,
            quantity: text_of(obj, "quantity"),
            order_no: text_of(obj, "order_no"),
            description: text_of(obj, "description"),
            base_fx,
            vat_fx,
            gross_eur,
            base_eur,
            vat_eur,
        });
    }
    Ok((out, errors))
}

fn line_json(l: &Line) -> Value {
    json!({
        "account_number": l.account,
        "product_id": l.product_id,
        "country": l.country,
        "supply_kind": l.supply,
        "rate_kind": l.rate_kind,
        "rate": dec::text(l.rate, 2),
        "gross": dec::money(l.gross),
        "currency": l.currency,
        "delivery_date": l.delivery_date,
        "fx_rate": dec::text(l.fx, 6),
        "gross_eur": dec::money(l.gross_eur),
        "base_eur": dec::money(l.base_eur),
        "vat_eur": dec::money(l.vat_eur),
        "base_fx": dec::money(l.base_fx),
        "vat_fx": dec::money(l.vat_fx),
        "quantity": l.quantity,
        "order_no": l.order_no,
        "description": l.description,
    })
}

fn totals(lines: &[Line]) -> (i128, i128, i128) {
    let mut b = 0i128;
    let mut v = 0i128;
    let mut g = 0i128;
    for l in lines {
        b += l.base_eur;
        v += l.vat_eur;
        g += l.gross_eur;
    }
    (b, v, g)
}

/// Обобщение по държава, вид доставка и ставка + таблица по валути.
fn summary(lines: &[Line]) -> Value {
    let mut groups: Vec<Value> = Vec::new();
    for l in lines {
        let key = (l.country.clone(), l.supply.clone(), l.rate_kind.clone(), dec::text(l.rate, 2));
        let found = groups.iter_mut().find(|g| {
            g["country"].as_str() == Some(key.0.as_str())
                && g["supply_kind"].as_str() == Some(key.1.as_str())
                && g["rate_kind"].as_str() == Some(key.2.as_str())
                && g["rate"].as_str() == Some(key.3.as_str())
        });
        match found {
            Some(g) => {
                g["count"] = json!(g["count"].as_i64().unwrap_or(0) + 1);
                for (k, val) in [("base_eur", l.base_eur), ("vat_eur", l.vat_eur), ("gross_eur", l.gross_eur)] {
                    let cur = dec::or0(g[k].as_str().unwrap_or("0"));
                    g[k] = json!(dec::money(cur + val));
                }
            }
            None => groups.push(json!({
                "country": l.country,
                "country_name": oss_rates::find(&l.country).map(|c| c.name).unwrap_or(""),
                "supply_kind": l.supply,
                "rate_kind": l.rate_kind,
                "rate": dec::text(l.rate, 2),
                "count": 1,
                "base_eur": dec::money(l.base_eur),
                "vat_eur": dec::money(l.vat_eur),
                "gross_eur": dec::money(l.gross_eur),
            })),
        }
    }
    let mut currencies: Vec<Value> = Vec::new();
    for l in lines {
        let found = currencies.iter_mut().find(|c| c["currency"].as_str() == Some(l.currency.as_str()));
        match found {
            Some(c) => {
                for (k, val) in [("gross", l.gross), ("base", l.base_fx), ("vat", l.vat_fx), ("gross_eur", l.gross_eur)] {
                    let cur = dec::or0(c[k].as_str().unwrap_or("0"));
                    c[k] = json!(dec::money(cur + val));
                }
            }
            None => currencies.push(json!({
                "currency": l.currency,
                "gross": dec::money(l.gross),
                "base": dec::money(l.base_fx),
                "vat": dec::money(l.vat_fx),
                "gross_eur": dec::money(l.gross_eur),
            })),
        }
    }
    for c in currencies.iter_mut() {
        let g = dec::or0(c["gross"].as_str().unwrap_or("0"));
        let e = dec::or0(c["gross_eur"].as_str().unwrap_or("0"));
        c["fx_rate"] = json!(dec::text(dec::div(e, g).unwrap_or(0), 6));
    }
    let (b, v, g) = totals(lines);
    json!({
        "groups": groups,
        "currencies": currencies,
        "total_base": dec::money(b),
        "total_vat": dec::money(v),
        "total_gross": dec::money(g),
    })
}

async fn require_oss(st: &AppState, company: i32) -> Result<(), ApiError> {
    if !oss::enabled(&st.db, company).await {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS режимът в Съюза не е включен в настройките на фирмата"));
    }
    Ok(())
}

async fn account(db: &Db, company: i32, number: &str) -> Result<posting::Acct, ApiError> {
    let rows = invoice_read::qry(db, &format!("SELECT id FROM accounts WHERE company_id = {company} AND number = {}", lit(number))).await?;
    let id = rows.first().map(|r| cell_i32_at(r, 0)).unwrap_or(0);
    if id <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("липсва сметка {number}")));
    }
    posting::by_id(db, company, id).await
}

const SEL: &str = "SELECT id, number, report_date, vat_period, counterpart_id, correction_of, correction_number, correction_date, correction_period, status, journal_entry_id, total_base, total_vat, total_gross, created_at FROM oss_reports";

fn report_json(r: &crate::db::Row) -> Value {
    json!({
        "id": cell_i32_at(r, 0),
        "number": cell_str(r, 1),
        "report_date": cell_str(r, 2),
        "vat_period": cell_str(r, 3),
        "counterpart_id": cell_i32_at(r, 4),
        "correction_of": cell_i32_at(r, 5),
        "correction_number": cell_str(r, 6),
        "correction_date": cell_str(r, 7),
        "correction_period": cell_str(r, 8),
        "status": cell_str(r, 9),
        "journal_entry_id": cell_i32_at(r, 10),
        "total_base": cell_str(r, 11),
        "total_vat": cell_str(r, 12),
        "total_gross": cell_str(r, 13),
        "created_at": cell_str(r, 14),
    })
}

async fn load(st: &AppState, company: i32, id: i32) -> Result<Value, ApiError> {
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE id = {id} AND company_id = {company}")).await?;
    let Some(r) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "OSS отчетът не е намерен"));
    };
    Ok(report_json(r))
}

async fn lines_of(db: &Db, report_id: i32) -> Result<Vec<Line>, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT account_number, product_id, country, supply_kind, rate_kind, rate, gross, currency, delivery_date, fx_rate, \
             gross_eur, base_eur, vat_eur, base_fx, vat_fx, quantity, order_no, description \
             FROM oss_report_lines WHERE report_id = {report_id} ORDER BY line_no, id"
        ),
    )
    .await?;
    Ok(rows
        .iter()
        .map(|r| Line {
            account: cell_str(r, 0),
            product_id: cell_i32_at(r, 1),
            country: cell_str(r, 2),
            supply: cell_str(r, 3),
            rate_kind: cell_str(r, 4),
            rate: dec::or0(&cell_str(r, 5)),
            gross: dec::or0(&cell_str(r, 6)),
            currency: cell_str(r, 7),
            delivery_date: cell_str(r, 8),
            fx: dec::or0(&cell_str(r, 9)),
            gross_eur: dec::or0(&cell_str(r, 10)),
            base_eur: dec::or0(&cell_str(r, 11)),
            vat_eur: dec::or0(&cell_str(r, 12)),
            base_fx: dec::or0(&cell_str(r, 13)),
            vat_fx: dec::or0(&cell_str(r, 14)),
            quantity: cell_str(r, 15),
            order_no: cell_str(r, 16),
            description: cell_str(r, 17),
        })
        .collect())
}

async fn save_lines(db: &Db, report_id: i32, lines: &[Line]) -> Result<(), ApiError> {
    invoice_read::exe(db, &format!("DELETE FROM oss_report_lines WHERE report_id = {report_id}")).await?;
    for (i, l) in lines.iter().enumerate() {
        let id = invoice_read::nid(db, "oss_report_lines").await?;
        invoice_read::exe(
            db,
            &format!(
                "INSERT INTO oss_report_lines (id, report_id, line_no, account_number, product_id, country, supply_kind, rate_kind, rate, gross, currency, \
                 delivery_date, fx_rate, gross_eur, base_eur, vat_eur, base_fx, vat_fx, quantity, order_no, description) \
                 VALUES ({id}, {report_id}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
                i + 1,
                lit(&l.account), l.product_id, lit(&l.country), lit(&l.supply), lit(&l.rate_kind),
                lit(&dec::text(l.rate, 2)), lit(&dec::money(l.gross)), lit(&l.currency), lit(&l.delivery_date),
                lit(&dec::text(l.fx, 6)), lit(&dec::money(l.gross_eur)), lit(&dec::money(l.base_eur)), lit(&dec::money(l.vat_eur)),
                lit(&dec::money(l.base_fx)), lit(&dec::money(l.vat_fx)), lit(&l.quantity), lit(&l.order_no), lit(&l.description)
            ),
        )
        .await?;
    }
    Ok(())
}

fn lines_arg(obj: &Map<String, Value>) -> Vec<Value> {
    obj.get("lines").and_then(|v| v.as_array()).cloned().unwrap_or_default()
}

/// Номер OSS-дд.мм.гггг; втори отчет за същия ден е „/2“, после „/3“.
async fn next_number(db: &Db, company: i32, date: &str) -> Result<String, ApiError> {
    let base = format!("OSS-{}.{}.{}", &date[8..10], &date[5..7], &date[..4]);
    let rows = invoice_read::qry(db, &format!("SELECT id FROM oss_reports WHERE company_id = {company} AND report_date = {}", lit(date))).await?;
    Ok(if rows.is_empty() { base } else { format!("{base}/{}", rows.len() + 1) })
}

pub async fn index(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<MonthQ>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let month = q.month.unwrap_or_default();
    let sql = if month.is_empty() {
        format!("{SEL} WHERE company_id = {company} ORDER BY report_date, id")
    } else {
        month_ok(&month)?;
        format!("{SEL} WHERE company_id = {company} AND vat_period = {} ORDER BY report_date, id", lit(&month))
    };
    let rows = invoice_read::qry(&st.db, &sql).await?;
    let mut items = Vec::new();
    for r in &rows {
        let mut v = report_json(r);
        let id = cell_i32_at(r, 0);
        let lines = lines_of(&st.db, id).await?;
        v["lines_count"] = json!(lines.len());
        items.push(v);
    }
    Ok(Json(json!({ "items": items, "month": month })))
}

pub async fn create(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    require_oss(&st, company).await?;
    let obj = form::object(&body)?;
    let report_date = form::required(form::str_field(obj, "report_date")?, "report_date")?;
    if !date_ok(&report_date) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "report_date трябва да е YYYY-MM-DD"));
    }
    crate::oss_decl::assert_unlocked(&st.db, company, &posting::month_of(&report_date)).await?;
    let (lines, _) = parse_lines(&st.db, &lines_arg(obj), &report_date, false).await?;
    let cp = match form::i32_field(obj, "counterpart_id")? {
        Some(v) if v > 0 => v,
        _ => oss::population(&st, company).await?,
    };
    let id = invoice_read::nid(&st.db, "oss_reports").await?;
    let number = next_number(&st.db, company, &report_date).await?;
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let (b, v, g) = totals(&lines);
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO oss_reports (id, company_id, number, report_date, vat_period, counterpart_id, correction_of, correction_number, correction_date, \
             correction_period, status, journal_entry_id, total_base, total_vat, total_gross, created_at) \
             VALUES ({id}, {company}, {}, {}, {}, {cp}, {}, {}, {}, {}, 'draft', 0, {}, {}, {}, {})",
            lit(&number), lit(&report_date), lit(&posting::month_of(&report_date)),
            form::i32_field(obj, "correction_of")?.unwrap_or(0),
            lit(&text_of(obj, "correction_number")), lit(&text_of(obj, "correction_date")), lit(&text_of(obj, "correction_period")),
            lit(&dec::money(b)), lit(&dec::money(v)), lit(&dec::money(g)), lit(&now)
        ),
    )
    .await?;
    save_lines(&st.db, id, &lines).await?;
    Ok((StatusCode::CREATED, Json(load(&st, company, id).await?)))
}

pub async fn show(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let mut rep = load(&st, company, id).await?;
    let lines = lines_of(&st.db, id).await?;
    rep["lines"] = json!(lines.iter().map(line_json).collect::<Vec<_>>());
    rep["summary"] = summary(&lines);
    Ok(Json(rep))
}

pub async fn update(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let rep = load(&st, company, id).await?;
    if rep["status"].as_str() != Some("draft") {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "създаден OSS отчет не се редактира — изтрийте го и го създайте наново"));
    }
    crate::oss_decl::assert_unlocked(&st.db, company, rep["vat_period"].as_str().unwrap_or("")).await?;
    let obj = form::object(&body)?;
    let report_date = match form::str_field(obj, "report_date")? {
        Some(d) if !d.trim().is_empty() => d.trim().to_string(),
        _ => rep["report_date"].as_str().unwrap_or("").to_string(),
    };
    if !date_ok(&report_date) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "report_date трябва да е YYYY-MM-DD"));
    }
    let rows = match obj.get("lines") {
        Some(_) => lines_arg(obj),
        None => serde_json::from_value::<Vec<Value>>(rep["lines"].clone()).unwrap_or_default(),
    };
    let (lines, _) = parse_lines(&st.db, &rows, &report_date, false).await?;
    let (b, v, g) = totals(&lines);
    let number = if report_date != rep["report_date"].as_str().unwrap_or("") {
        next_number(&st.db, company, &report_date).await?
    } else {
        rep["number"].as_str().unwrap_or("").to_string()
    };
    invoice_read::exe(
        &st.db,
        &format!(
            "UPDATE oss_reports SET number = {}, report_date = {}, vat_period = {}, total_base = {}, total_vat = {}, total_gross = {} WHERE id = {id} AND company_id = {company}",
            lit(&number), lit(&report_date), lit(&posting::month_of(&report_date)),
            lit(&dec::money(b)), lit(&dec::money(v)), lit(&dec::money(g))
        ),
    )
    .await?;
    save_lines(&st.db, id, &lines).await?;
    show(State(st), headers, Path(id)).await
}

pub async fn preview(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let rep = load(&st, company, id).await?;
    let lines = lines_of(&st.db, id).await?;
    let rows: Vec<Value> = lines.iter().map(line_json).collect();
    let date = rep["report_date"].as_str().unwrap_or("").to_string();
    let (parsed, errors) = parse_lines(&st.db, &rows, &date, true).await?;
    Ok(Json(json!({
        "errors": errors,
        "summary": summary(&parsed),
        "lines": parsed.iter().map(line_json).collect::<Vec<_>>(),
    })))
}

pub async fn confirm(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    require_oss(&st, company).await?;
    let rep = load(&st, company, id).await?;
    if rep["status"].as_str() == Some("created") {
        return Err(api_err(StatusCode::CONFLICT, "OSS отчетът вече е създаден"));
    }
    crate::oss_decl::assert_unlocked(&st.db, company, rep["vat_period"].as_str().unwrap_or("")).await?;
    let date = rep["report_date"].as_str().unwrap_or("").to_string();
    let lines = lines_of(&st.db, id).await?;
    let rows: Vec<Value> = lines.iter().map(line_json).collect();
    let (parsed, errors) = parse_lines(&st.db, &rows, &date, true).await?;
    if !errors.is_empty() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("прегледът откри {} проблема — отчетът не се създава", errors.len())));
    }
    if parsed.is_empty() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "няма редове в OSS отчета"));
    }
    save_lines(&st.db, id, &parsed).await?;
    let (b, v, g) = totals(&parsed);
    let a411 = account(&st.db, company, "411").await?;
    let a4534 = account(&st.db, company, oss::VAT_ACCOUNT).await?;
    let mut sides: Vec<Side> = Vec::new();
    if g != 0 {
        sides.push(Side { account: a411, direction: "debit", amount: dec::money(g) });
    }
    for num in REVENUE {
        let sum: i128 = parsed.iter().filter(|l| &l.account == num).map(|l| l.base_eur).sum();
        if sum != 0 {
            sides.push(Side { account: account(&st.db, company, num).await?, direction: "credit", amount: dec::money(sum) });
        }
    }
    if v != 0 {
        sides.push(Side { account: a4534, direction: "credit", amount: dec::money(v) });
    }
    let number = rep["number"].as_str().unwrap_or("").to_string();
    let cp_id = rep["counterpart_id"].as_i64().unwrap_or(0) as i32;
    let cp_name = invoice_read::qry(&st.db, &format!("SELECT name FROM counterparts WHERE id = {cp_id}"))
        .await?
        .first()
        .map(|r| cell_str(r, 0))
        .unwrap_or_default();
    let desc = format!("OSS отчет {number} за {}", posting::month_of(&date));
    let entry = stock_journal::write_chunked(&st.db, company, DOC_TYPE, id, &number, &date, &desc, &sides).await?;
    if entry > 0 {
        invoice_read::exe(&st.db, &format!("UPDATE journal_entries SET counterpart_id = {cp_id}, counterpart_name = {}, vat_type = 'no_vat' WHERE document_type = {} AND document_id = {id} AND company_id = {company}", lit(&cp_name), lit(DOC_TYPE))).await?;
    }
    invoice_read::exe(
        &st.db,
        &format!(
            "UPDATE oss_reports SET status = 'created', journal_entry_id = {entry}, total_base = {}, total_vat = {}, total_gross = {} WHERE id = {id} AND company_id = {company}",
            lit(&dec::money(b)), lit(&dec::money(v)), lit(&dec::money(g))
        ),
    )
    .await?;
    show(State(st), headers, Path(id)).await
}

pub async fn remove(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<StatusCode, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let rep = load(&st, company, id).await?;
    crate::oss_decl::assert_unlocked(&st.db, company, rep["vat_period"].as_str().unwrap_or("")).await?;
    stock_journal::wipe_doc(&st.db, company, DOC_TYPE, id).await?;
    invoice_read::exe(&st.db, &format!("DELETE FROM oss_report_lines WHERE report_id = {id}")).await?;
    invoice_read::exe(&st.db, &format!("DELETE FROM oss_reports WHERE id = {id} AND company_id = {company}")).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn copy(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    require_oss(&st, company).await?;
    let rep = load(&st, company, id).await?;
    let lines = lines_of(&st.db, id).await?;
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    crate::oss_decl::assert_unlocked(&st.db, company, &posting::month_of(&today)).await?;
    let nid = invoice_read::nid(&st.db, "oss_reports").await?;
    let number = next_number(&st.db, company, &today).await?;
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let (b, v, g) = totals(&lines);
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO oss_reports (id, company_id, number, report_date, vat_period, counterpart_id, correction_of, correction_number, correction_date, \
             correction_period, status, journal_entry_id, total_base, total_vat, total_gross, created_at) \
             VALUES ({nid}, {company}, {}, {}, {}, {}, 0, '', '', '', 'draft', 0, {}, {}, {}, {})",
            lit(&number), lit(&today), lit(&posting::month_of(&today)),
            rep["counterpart_id"].as_i64().unwrap_or(0),
            lit(&dec::money(b)), lit(&dec::money(v)), lit(&dec::money(g)), lit(&now)
        ),
    )
    .await?;
    save_lines(&st.db, nid, &lines).await?;
    Ok((StatusCode::CREATED, Json(load(&st, company, nid).await?)))
}

pub async fn print(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>, Query(q): Query<FormatQ>) -> Result<axum::response::Response, ApiError> {
    let sub = auth_sub(&st, &headers)?;
    let company = active_or_one(&st, &sub).await?;
    let rep = load(&st, company, id).await?;
    let lines = lines_of(&st.db, id).await?;
    let co = invoice_read::qry(&st.db, &format!("SELECT name, eik FROM companies WHERE id = {company}")).await?;
    let (cname, ceik) = match co.first() {
        Some(c) => (cell_str(c, 0), cell_str(c, 1)),
        None => (String::new(), String::new()),
    };
    let number = rep["number"].as_str().unwrap_or("");
    let mut blocks = vec![
        crate::report::Block::Head(format!("{cname} · ЕИК {ceik}")),
        crate::report::Block::Head(format!("OSS отчет {number} — {}", rep["report_date"].as_str().unwrap_or(""))),
        crate::report::Block::Line(format!("ДДС месец {} · режим в Съюза (чл.156 ЗДДС)", rep["vat_period"].as_str().unwrap_or(""))),
    ];
    let mut t = vec![vec!["Сметка".into(), "Държава".into(), "Вид".into(), "Ставка".into(), "Сума с ДДС".into(), "Валута".into(), "Курс".into(), "Основа (EUR)".into(), "ДДС (EUR)".into()]];
    for l in &lines {
        t.push(vec![
            l.account.clone(),
            format!("{} {}", l.country, oss_rates::find(&l.country).map(|c| c.name).unwrap_or("")),
            if l.supply == "services" { "услуги".into() } else { "стоки".into() },
            format!("{}%", dec::text(l.rate, 2)),
            dec::money(l.gross),
            l.currency.clone(),
            dec::text(l.fx, 6),
            dec::money(l.base_eur),
            dec::money(l.vat_eur),
        ]);
    }
    blocks.push(crate::report::Block::Table(t));
    let s = summary(&lines);
    let mut by = vec![vec!["Държава".into(), "Вид".into(), "Ставка".into(), "Брой".into(), "Основа (EUR)".into(), "ДДС (EUR)".into()]];
    for g in s["groups"].as_array().unwrap_or(&Vec::new()) {
        by.push(vec![
            g["country_name"].as_str().unwrap_or("").to_string(),
            if g["supply_kind"].as_str() == Some("services") { "услуги".into() } else { "стоки".into() },
            format!("{}%", g["rate"].as_str().unwrap_or("")),
            g["count"].as_i64().unwrap_or(0).to_string(),
            g["base_eur"].as_str().unwrap_or("0.00").to_string(),
            g["vat_eur"].as_str().unwrap_or("0.00").to_string(),
        ]);
    }
    blocks.push(crate::report::Block::Head("Обобщение по държава и ставка".into()));
    blocks.push(crate::report::Block::Table(by));
    blocks.push(crate::report::Block::Totals(vec![
        vec!["Данъчна основа (EUR)".into(), s["total_base"].as_str().unwrap_or("0.00").to_string()],
        vec!["ДДС по OSS режим (EUR)".into(), s["total_vat"].as_str().unwrap_or("0.00").to_string()],
        vec!["Общо с ДДС (EUR)".into(), s["total_gross"].as_str().unwrap_or("0.00").to_string()],
    ]));
    let format = q.format.unwrap_or_else(|| "pdf".into());
    let bytes = crate::print_sheet::render(&blocks, &format)?;
    let filename = format!("oss-{}.{}", number.replace('/', "-"), format);
    Ok(crate::print_sheet::attachment(bytes, crate::print_sheet::mime(&format), &filename))
}

pub async fn countries(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    auth_sub(&st, &headers)?;
    Ok(Json(oss_rates::list_json()))
}