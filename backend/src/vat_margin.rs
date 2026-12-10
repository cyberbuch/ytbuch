//! Режим на облагане на маржа (чл.143-151 ЗДДС, чл.88-94 ППЗДДС).
//! Стока втора употреба = отделен продукт с количество 1; покупната цена за
//! маржа е платеното на доставчика (без ремонт/транспорт), продажната — всичко
//! получено от клиента. ДДС = положителен марж × 20/120; отрицателният марж е 0.
//! Месечен протокол чл.90 ППЗДДС: Дт 702 / Кт 453 на последния ден на месеца,
//! ред в дневника за продажби (вид 09, контрагент = фирмата); износът по чл.146
//! е основа при 0% (колона 21) без контировъчен ред. Корекциите от предходни
//! периоди са отделен протокол за месеца на известието.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{cell_i32_at, cell_str, lit, Db};
use crate::dec;
use crate::form::{self, active_or_one, auth_sub};
use crate::invoice_money::cents;
use crate::invoice_read;
use crate::posting::{self, Side};
use crate::vat_fmt::is_credit_doc;
use crate::{api_err, AppState, ApiError};

#[derive(Deserialize, Default)]
pub struct MonthQ {
    pub month: Option<String>,
}

#[derive(Clone)]
struct Event {
    product: i32,
    date: String,
    qty: i128,
    amount: i128,
    kind: String,
    doc: String,
}

fn month_bounds(month: &str) -> Result<(String, String, String), ApiError> {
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
    let next = chrono::NaiveDate::from_ymd_opt(ny, nm, 1).ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалиден месец"))?;
    let prev_end = chrono::NaiveDate::from_ymd_opt(y, m, 1).ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалиден месец"))? - chrono::Duration::days(1);
    Ok((format!("{y}-{m:02}-01"), (next - chrono::Duration::days(1)).format("%Y-%m-%d").to_string(), prev_end.format("%Y-%m-%d").to_string()))
}

async fn events(db: &Db, company: i32) -> Result<Vec<Event>, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT i.number, i.issue_date, i.document_type, e.margin_kind, le.product_id, l.quantity, l.total_amount \
             FROM invoices i, invoice_extra e, invoice_lines l LEFT JOIN invoice_line_extra le ON l.id = le.id \
             WHERE i.id = e.id AND l.invoice_id = i.id AND i.company_id = {company} AND i.status = 'posted' AND e.margin_kind IS NOT NULL ORDER BY i.issue_date, i.id, l.id"
        ),
    )
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        let kind = cell_str(r, 3);
        if !is_purchase(&kind) && !is_sale(&kind) {
            continue;
        }
        let doc_type = cell_str(r, 2);
        let mut amount = cents(&cell_str(r, 6)).unwrap_or(0) as i128 * 10_000;
        let mut qty = dec::or0(&cell_str(r, 5));
        if is_credit_doc(&doc_type) {
            if amount > 0 {
                amount = -amount;
            }
            if qty > 0 {
                qty = -qty;
            }
        }
        out.push(Event {
            product: cell_i32_at(r, 4),
            date: cell_str(r, 1),
            qty,
            amount,
            kind,
            doc: cell_str(r, 0),
        });
    }
    Ok(out)
}

fn is_purchase(k: &str) -> bool {
    k == "purchase_no_doc" || k == "purchase_invoice"
}

fn is_sale(k: &str) -> bool {
    k == "sale" || k == "sale_export"
}

fn sum_until(ev: &[Event], product: i32, until: &str, pred: impl Fn(&str) -> bool) -> (i128, i128, bool) {
    let mut qty = 0i128;
    let mut amount = 0i128;
    let mut any = false;
    for e in ev {
        if e.product == product && e.date.as_str() <= until && pred(&e.kind) {
            qty += e.qty;
            amount += e.amount;
            any = true;
        }
    }
    (qty, amount, any)
}

async fn opening_price(db: &Db, company: i32, product: i32, year: i32) -> Option<i128> {
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT margin_price FROM opening_balances WHERE company_id = {company} AND product_id = {product} AND fiscal_year <= {year} AND margin_price IS NOT NULL ORDER BY fiscal_year DESC, id DESC"
        ),
    )
    .await
    .ok()?;
    let raw = cell_str(rows.first()?, 0);
    if raw.trim().is_empty() {
        return None;
    }
    cents(&raw).map(|v| v as i128 * 10_000)
}

/// ДДС и основа върху положителния марж; износът е основа при 0%.
fn vat_of(margin: i128, kind: &str) -> (i128, i128) {
    if margin <= 0 {
        return (0, 0);
    }
    if kind == "sale_export" {
        return (margin, 0);
    }
    let vat = dec::div(dec::mul(margin, dec::or0("20")).unwrap_or(0), dec::or0("120")).unwrap_or(0);
    (margin - vat, vat)
}

struct Calc {
    product: i32,
    name: String,
    kind: String,
    purchase: i128,
    purchase_source: String,
    sale_amount: i128,
    sale_qty: i128,
    margin: i128,
    base: i128,
    vat: i128,
    deliveries_vat: i128,
    deliveries_base: i128,
    corrections_vat: i128,
    corrections_base: i128,
    in_month: bool,
    docs: Vec<String>,
}

async fn compute(db: &Db, company: i32, month: &str) -> Result<(Vec<Calc>, Vec<String>, Vec<String>), ApiError> {
    let (first, end, prev_end) = month_bounds(month)?;
    let ev = events(db, company).await?;
    let year: i32 = end[..4].parse().unwrap_or(2026);
    let prev_year: i32 = prev_end[..4].parse().unwrap_or(2026);
    let mut products: Vec<i32> = Vec::new();
    for e in &ev {
        if is_sale(&e.kind) && e.product > 0 && !products.contains(&e.product) {
            products.push(e.product);
        }
    }
    let mut blocks: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut calcs: Vec<Calc> = Vec::new();
    for p in products {
        let kinds: Vec<String> = ev.iter().filter(|e| e.product == p && is_sale(&e.kind)).map(|e| e.kind.clone()).collect();
        let kind = kinds.first().cloned().unwrap_or_default();
        if kinds.iter().any(|k| k != &kind) {
            blocks.push(format!("продукт #{p}: две различни операции по марж"));
            continue;
        }
        let (qty_end, amt_end, _) = sum_until(&ev, p, &end, is_sale);
        // продажби от предходни периоди + ценови промени/разваляния през месеца
        let mut prior_amt_m = 0i128;
        let mut prior_amt_prev = 0i128;
        let mut new_amt_m = 0i128;
        for e in &ev {
            if e.product != p || !is_sale(&e.kind) || e.date.as_str() > end.as_str() {
                continue;
            }
            if e.date.as_str() < first.as_str() {
                prior_amt_m += e.amount;
                prior_amt_prev += e.amount;
            } else if e.qty <= 0 {
                prior_amt_m += e.amount;
            } else {
                new_amt_m += e.amount;
            }
        }
        let amt_before = prior_amt_m;
        let in_month = ev.iter().any(|e| e.product == p && is_sale(&e.kind) && e.date.as_str() >= first.as_str() && e.date.as_str() <= end.as_str());
        if qty_end != 0 && qty_end != dec::or0("1") {
            blocks.push(format!("продукт #{p}: продадено количество {qty_end} (трябва 0 или 1)"));
        }
        let (pq, _, any_purchase) = sum_until(&ev, p, &end, is_purchase);
        let purchase = if any_purchase {
            Some(sum_until(&ev, p, &end, is_purchase).1)
        } else {
            opening_price(db, company, p, year).await
        };
        let purchase_prev = if sum_until(&ev, p, &prev_end, is_purchase).2 {
            Some(sum_until(&ev, p, &prev_end, is_purchase).1)
        } else {
            opening_price(db, company, p, prev_year).await
        };
        let Some(purchase) = purchase else {
            blocks.push(format!("продукт #{p}: няма покупка по маржа и няма покупна цена в началните салда"));
            continue;
        };
        let purchase_prev = purchase_prev.unwrap_or(purchase);
        if pq < 0 && qty_end > 0 {
            blocks.push(format!("продукт #{p}: развалена покупка на вече продадена стока"));
        }
        // кредитно известие за разваляне трябва да е с цялата сума на продажбата
        for e in &ev {
            if e.product == p && is_sale(&e.kind) && e.qty < 0 && e.date.as_str() <= end.as_str() {
                let (_, before, _) = sum_until(&ev, p, &e.date, is_sale);
                let sale_before = before - e.amount;
                if -e.amount != sale_before {
                    blocks.push(format!("продукт #{p}: известие за разваляне {} не е с цялата сума на продажбата", e.doc));
                }
            }
        }
        let margin = amt_end - purchase;
        let (base, vat) = vat_of(margin, &kind);
        let (base_prior_m, vat_prior_m) = vat_of(prior_amt_m - purchase, &kind);
        let (base_prior_prev, vat_prior_prev) = vat_of(prior_amt_prev - purchase_prev, &kind);
        let _ = new_amt_m;
        let name = invoice_read::qry(db, &format!("SELECT name FROM products WHERE id = {p} AND company_id = {company}"))
            .await
            .ok()
            .and_then(|r| r.first().map(|r| cell_str(r, 0)))
            .unwrap_or_else(|| format!("#{p}"));
        calcs.push(Calc {
            product: p,
            name,
            kind: kind.clone(),
            purchase,
            purchase_source: if any_purchase { "покупка".into() } else { "начално салдо".into() },
            sale_amount: amt_end,
            sale_qty: qty_end,
            margin,
            base,
            vat,
            deliveries_vat: vat - vat_prior_m,
            deliveries_base: base - base_prior_m,
            corrections_vat: vat_prior_m - vat_prior_prev,
            corrections_base: base_prior_m - base_prior_prev,
            in_month,
            docs: ev.iter().filter(|e| e.product == p && is_sale(&e.kind) && e.date.as_str() <= end.as_str()).map(|e| e.doc.clone()).collect(),
        });
        if ev.iter().any(|e| e.product == p && is_purchase(&e.kind) && e.qty == 0 && e.date.as_str() <= end.as_str()) {
            notes.push(format!("продукт #{p}: втори покупен документ без количество влиза в покупната цена"));
        }
    }
    // корекции стъпват на издаден протокол за предходния месец
    let prev_month = &prev_end[..7];
    let has_corr = calcs.iter().any(|c| c.corrections_vat != 0 || c.corrections_base != 0);
    if has_corr {
        let prev_proto = invoice_read::qry(
            db,
            &format!("SELECT id FROM margin_protocols WHERE company_id = {company} AND month = {} AND status = 'created'", lit(prev_month)),
        )
        .await?;
        if prev_proto.is_empty() {
            let any_prev_sale = calcs.iter().any(|c| c.sale_amount != 0 && c.in_month == false);
            if any_prev_sale {
                blocks.push(format!("няма издаден протокол за {prev_month} — корекциите стъпват на него"));
            }
        }
    }
    Ok((calcs, blocks, notes))
}

fn calc_json(c: &Calc) -> Value {
    json!({
        "product_id": c.product,
        "name": c.name,
        "kind": c.kind,
        "purchase_price": dec::money(c.purchase),
        "purchase_source": c.purchase_source,
        "sale_price": dec::money(c.sale_amount),
        "quantity": dec::qty(c.sale_qty),
        "margin": dec::money(c.margin),
        "base": dec::money(c.base),
        "vat": dec::money(c.vat),
        "deliveries_base": dec::money(c.deliveries_base),
        "deliveries_vat": dec::money(c.deliveries_vat),
        "corrections_base": dec::money(c.corrections_base),
        "corrections_vat": dec::money(c.corrections_vat),
        "in_month": c.in_month,
        "docs": c.docs,
    })
}

async fn protocol_rows(db: &Db, company: i32, month: &str) -> Result<Vec<Value>, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!("SELECT id, kind, status, journal_entry_id, total_vat, data FROM margin_protocols WHERE company_id = {company} AND month = {} ORDER BY kind", lit(month)),
    )
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "id": cell_i32_at(r, 0),
                "kind": cell_str(r, 1),
                "status": cell_str(r, 2),
                "journal_entry_id": cell_i32_at(r, 3),
                "total_vat": cell_str(r, 4),
                "data": serde_json::from_str::<Value>(&cell_str(r, 5)).unwrap_or(json!({})),
            })
        })
        .collect())
}

pub async fn show(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<MonthQ>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let month = q.month.unwrap_or_default();
    let (first, end, _) = month_bounds(&month)?;
    let (calcs, blocks, notes) = compute(&st.db, company, &month).await?;
    let protocols = protocol_rows(&st.db, company, &month).await?;
    let stale = {
        let mut stored: Vec<Value> = Vec::new();
        for p in &protocols {
            if let Some(rs) = p["data"]["rows"].as_array() {
                stored.extend(rs.iter().cloned());
            }
        }
        let key = |v: &Value| {
            (
                v["product_id"].as_i64().unwrap_or(0),
                v["purchase_price"].as_str().unwrap_or("").to_string(),
                v["sale_price"].as_str().unwrap_or("").to_string(),
                v["base"].as_str().unwrap_or("").to_string(),
                v["vat"].as_str().unwrap_or("").to_string(),
                v["deliveries_vat"].as_str().unwrap_or("").to_string(),
                v["corrections_vat"].as_str().unwrap_or("").to_string(),
            )
        };
        let mut sm: Vec<_> = stored.iter().map(key).collect();
        sm.sort();
        let mut cm: Vec<_> = calcs
            .iter()
            .filter(|c| c.in_month || c.corrections_vat != 0 || c.corrections_base != 0)
            .map(|c| key(&calc_json(c)))
            .collect();
        cm.sort();
        !protocols.is_empty() && sm != cm
    };
    Ok(Json(json!({
        "month": month,
        "first": first,
        "end": end,
        "rows": calcs.iter().map(calc_json).collect::<Vec<_>>(),
        "blocks": blocks,
        "notes": notes,
        "protocols": protocols,
        "unissued_117": unissued_117(&st.db, company, &month).await?,
        "stale": stale,
    })))
}

/// Номер от номерацията на протоколите (09) — отделна от фактурите и
/// известията. Издадените протоколи по маржа също се броят.
async fn next_protocol_number(st: &AppState, company: i32) -> Result<String, ApiError> {
    let mut n = crate::invoices::next_out(st, company, "09").await?;
    let rows = invoice_read::qry(&st.db, &format!("SELECT data FROM margin_protocols WHERE company_id = {company}")).await?;
    let mut used = Vec::new();
    for r in &rows {
        if let Ok(v) = serde_json::from_str::<Value>(&cell_str(r, 0)) {
            if let Some(num) = v["number"].as_str() {
                used.push(num.to_string());
            }
        }
    }
    while used.contains(&n) {
        let v: i64 = n.trim().parse().unwrap_or(0);
        n = format!("{:0>width$}", v + 1, width = n.len());
    }
    Ok(n)
}

async fn account_by_number(db: &Db, company: i32, number: &str) -> Result<i32, ApiError> {
    let rows = invoice_read::qry(db, &format!("SELECT id FROM accounts WHERE company_id = {company} AND number = {}", lit(number))).await?;
    if let Some(r) = rows.first() {
        return Ok(cell_i32_at(r, 0));
    }
    let rows = invoice_read::qry(db, &format!("SELECT id FROM accounts WHERE company_id = {company} AND number LIKE '{}%' ORDER BY number, id", lit(number))).await?;
    rows.first().map(|r| cell_i32_at(r, 0)).ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("няма сметка {number}")))
}

pub async fn create(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let sub = auth_sub(&st, &headers)?;
    let company = active_or_one(&st, &sub).await?;
    let obj = form::object(&body)?;
    let month = form::required(form::str_field(obj, "month")?, "month")?;
    let (_, end, _) = month_bounds(&month)?;
    crate::periods::assert_open(&st.db, company, &month).await?;
    let existing = protocol_rows(&st.db, company, &month).await?;
    if !existing.is_empty() {
        return Err(api_err(StatusCode::CONFLICT, "вече има протокол за този месец — изтрийте го първо"));
    }
    let unissued = unissued_117(&st.db, company, &month).await?;
    if unissued > 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("има {unissued} неиздадени протокола по чл.117 за {month} — издайте ги преди маржа")));
    }
    let (calcs, blocks, notes) = compute(&st.db, company, &month).await?;
    if !blocks.is_empty() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, blocks.join("; ")));
    }
    let a702 = account_by_number(&st.db, company, "702").await?;
    let a453 = match account_by_number(&st.db, company, "4532").await {
        Ok(v) => v,
        Err(_) => account_by_number(&st.db, company, "453").await?,
    };
    let acc702 = posting::by_id(&st.db, company, a702).await?;
    let acc453 = posting::by_id(&st.db, company, a453).await?;
    let mut made: Vec<(&str, i32)> = Vec::new();
    for kind in ["deliveries", "corrections"] {
        let rows: Vec<&Calc> = calcs
            .iter()
            .filter(|c| if kind == "deliveries" { c.in_month && (c.deliveries_vat > 0 || (c.kind == "sale_export" && c.deliveries_base > 0)) } else { c.corrections_vat != 0 || c.corrections_base != 0 })
            .collect();
        if rows.is_empty() {
            continue;
        }
        let mut sides: Vec<Side> = Vec::new();
        let mut base20 = 0i128;
        let mut vat20 = 0i128;
        let mut base0 = 0i128;
        let mut total_vat = 0i128;
        for c in &rows {
            let (b, v) = if kind == "deliveries" { (c.deliveries_base, c.deliveries_vat) } else { (c.corrections_base, c.corrections_vat) };
            if c.kind == "sale_export" {
                base0 += b;
            } else {
                base20 += b;
                vat20 += v;
            }
            total_vat += v;
            if v > 0 {
                sides.push(Side { account: acc702.clone(), direction: "debit", amount: dec::money(v) });
                sides.push(Side { account: acc453.clone(), direction: "credit", amount: dec::money(v) });
            } else if v < 0 {
                sides.push(Side { account: acc453.clone(), direction: "debit", amount: dec::money(-v) });
                sides.push(Side { account: acc702.clone(), direction: "credit", amount: dec::money(-v) });
            }
        }
        let number = next_protocol_number(&st, company).await?;
        // Износът само с положителен марж няма контировъчни редове, но документът
        // трябва да съществува, за да влезе редът в дневника за продажбите.
        let entry = posting::write_entry(&st.db, company, &end, "margin_protocol", 0, &number, &format!("Протокол чл.90 марж {month}"), 0, "", &month, &sides).await?;
        invoice_read::exe(&st.db, &format!("UPDATE journal_entries SET vat_type = 'sales' WHERE id = {entry}")).await?;
        let data = json!({
            "rows": rows.iter().map(|c| calc_json(c)).collect::<Vec<_>>(),
            "base20": dec::money(base20),
            "vat20": dec::money(vat20),
            "base0": dec::money(base0),
            "number": number,
        });
        let id = invoice_read::nid(&st.db, "margin_protocols").await?;
        let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        invoice_read::exe(
            &st.db,
            &format!(
                "INSERT INTO margin_protocols (id, company_id, month, kind, status, journal_entry_id, total_vat, data, created_at) \
                 VALUES ({id}, {company}, {}, {}, 'created', {entry}, {}, {}, {})",
                lit(&month), lit(kind), lit(&dec::money(total_vat)), lit(&data.to_string()), lit(&now)
            ),
        )
        .await?;
        made.push((kind, entry));
    }
    for (kind, entry) in &made {
        if *entry <= 0 {
            continue;
        }
        let protocol = build_pdf(&st.db, company, &month, kind, "protocol").await?;
        crate::journal_files::attach_generated(&st.db, *entry, &format!("protokol-chl90-{month}-{kind}.pdf"), &protocol).await?;
        if *kind == "deliveries" {
            let report = build_pdf(&st.db, company, &month, kind, "report").await?;
            crate::journal_files::attach_generated(&st.db, *entry, &format!("otchet-chl120-{month}.pdf"), &report).await?;
        }
    }
    let _ = notes;
    Ok(Json(json!({ "month": month, "created": made.iter().map(|(k, _)| *k).collect::<Vec<_>>(), "protocols": protocol_rows(&st.db, company, &month).await? })))
}

pub async fn delete(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<MonthQ>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let month = q.month.unwrap_or_default();
    month_bounds(&month)?;
    crate::periods::assert_open(&st.db, company, &month).await?;
    let rows = protocol_rows(&st.db, company, &month).await?;
    for p in &rows {
        let eid = p["journal_entry_id"].as_i64().unwrap_or(0) as i32;
        if eid > 0 {
            crate::journal_files::remove_for_entry(&st.db, eid).await?;
            invoice_read::wipe_journal(&st.db, eid).await?;
        }
        let id = p["id"].as_i64().unwrap_or(0) as i32;
        invoice_read::exe(&st.db, &format!("DELETE FROM margin_protocols WHERE id = {id}")).await?;
    }
    Ok(Json(json!({ "month": month, "deleted": rows.len() })))
}

/// Ред в дневника за продажбите за създаден протокол (вид 09, контрагент = фирмата).
pub(crate) async fn register_line(db: &Db, company: i32, entry_id: i32) -> Result<Option<Value>, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!("SELECT kind, data FROM margin_protocols WHERE company_id = {company} AND journal_entry_id = {entry_id}"),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let data: Value = serde_json::from_str(&cell_str(row, 1)).unwrap_or(json!({}));
    Ok(Some(json!({
        "kind": cell_str(row, 0),
        "base20": cents(&data["base20"].as_str().unwrap_or("0")).unwrap_or(0),
        "vat20": cents(&data["vat20"].as_str().unwrap_or("0")).unwrap_or(0),
        "base0": cents(&data["base0"].as_str().unwrap_or("0")).unwrap_or(0),
        "number": data["number"].as_str().unwrap_or(""),
    })))
}
/// Протокол е нужен само при положителен ДДС/основа за месеца или корекция.
/// Месец само с нулеви и отрицателни маржове не иска протокол.
fn protocol_needed(calcs: &[Calc]) -> bool {
    calcs.iter().any(|c| {
        (c.in_month && (c.deliveries_vat > 0 || (c.kind == "sale_export" && c.deliveries_base > 0)))
            || c.corrections_vat != 0
            || c.corrections_base != 0
    })
}

/// Приключването на месеца/ДДС изисква актуален протокол, ако има марж продажби.
pub(crate) async fn closing_guard(db: &Db, company: i32, month: &str) -> Result<(), ApiError> {
    let (calcs, _, _) = compute(db, company, month).await?;
    let rows = invoice_read::qry(
        db,
        &format!("SELECT kind, data FROM margin_protocols WHERE company_id = {company} AND month = {} AND status = 'created'", lit(month)),
    )
    .await?;
    if rows.is_empty() {
        if protocol_needed(&calcs) {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("има продажби по маржа за {month} без издаден протокол чл.90 ППЗДДС")));
        }
        return Ok(());
    }
    let mut stored: Vec<Value> = Vec::new();
    for r in &rows {
        let data: Value = serde_json::from_str(&cell_str(r, 1)).unwrap_or(json!({}));
        if let Some(rs) = data["rows"].as_array() {
            stored.extend(rs.iter().cloned());
        }
    }
    let key = |v: &Value| {
        (
            v["product_id"].as_i64().unwrap_or(0),
            v["purchase_price"].as_str().unwrap_or("").to_string(),
            v["sale_price"].as_str().unwrap_or("").to_string(),
            v["vat"].as_str().unwrap_or("").to_string(),
            v["deliveries_vat"].as_str().unwrap_or("").to_string(),
            v["corrections_vat"].as_str().unwrap_or("").to_string(),
        )
    };
    let mut sm: Vec<_> = stored.iter().map(key).collect();
    sm.sort();
    let mut cm: Vec<_> = calcs.iter().filter(|c| c.in_month || c.corrections_vat != 0 || c.corrections_base != 0).map(|c| key(&calc_json(c))).collect();
    cm.sort();
    if sm != cm {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("протоколът за марж за {month} не отразява актуалните продажби — изтрийте го и го създайте наново")));
    }
    Ok(())
}

#[derive(Deserialize, Default)]
pub struct PrintQ {
    month: Option<String>,
    doc: Option<String>,
    kind: Option<String>,
}

/// PDF: протокол по чл.90 ППЗДДС или отчет по чл.120, ал.1 ЗДДС.
pub(crate) async fn build_pdf(db: &Db, company: i32, month: &str, kind: &str, doc: &str) -> Result<Vec<u8>, ApiError> {
    month_bounds(month)?;
    let rows = invoice_read::qry(
        db,
        &format!("SELECT kind, data FROM margin_protocols WHERE company_id = {company} AND month = {} AND kind = {} AND status = 'created'", lit(&month), lit(&kind)),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "няма издаден протокол за този месец"));
    };
    let data: Value = serde_json::from_str(&cell_str(row, 1)).unwrap_or(json!({}));
    let empty = Vec::new();
    let prs = data["rows"].as_array().unwrap_or(&empty);
    let co = invoice_read::qry(db, &format!("SELECT name, eik FROM companies WHERE id = {company}")).await?;
    let (cname, ceik) = match co.first() {
        Some(c) => (cell_str(c, 0), cell_str(c, 1)),
        None => (String::new(), String::new()),
    };
    let mut blocks = vec![
        crate::report::Block::Head(format!("{cname} · ЕИК {ceik}")),
    ];
    if doc == "report" {
        blocks.push(crate::report::Block::Head(format!("Отчет по чл.120, ал.1 ЗДДС — {month}")));
        let mut t = vec![vec!["Стока".into(), "К-во".into(), "Документ".into(), "Основа".into(), "Ставка".into(), "ДДС".into()]];
        for r in prs {
            let rate = if r["kind"].as_str() == Some("sale_export") { "0%" } else { "20%" };
            t.push(vec![
                r["name"].as_str().unwrap_or("").to_string(),
                r["quantity"].as_str().unwrap_or("").to_string(),
                r["docs"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
                r["base"].as_str().unwrap_or("").to_string(),
                rate.into(),
                r["vat"].as_str().unwrap_or("").to_string(),
            ]);
        }
        blocks.push(crate::report::Block::Table(t));
    } else {
        let title = if kind == "corrections" {
            format!("Протокол по чл.90 ППЗДДС — корекции на доставки от предходни периоди — {month}")
        } else {
            format!("Протокол по чл.90 ППЗДДС — {month}")
        };
        blocks.push(crate::report::Block::Head(title));
        blocks.push(crate::report::Block::Line(format!("№ {}", data["number"].as_str().unwrap_or(""))));
        let mut t = vec![vec!["Стока".into(), "Покупна цена".into(), "Продажна цена".into(), "Разлика".into(), "Основа".into(), "ДДС".into()]];
        for r in prs {
            t.push(vec![
                r["name"].as_str().unwrap_or("").to_string(),
                r["purchase_price"].as_str().unwrap_or("").to_string(),
                r["sale_price"].as_str().unwrap_or("").to_string(),
                r["margin"].as_str().unwrap_or("").to_string(),
                if kind == "corrections" { r["corrections_base"].as_str().unwrap_or("").to_string() } else { r["deliveries_base"].as_str().unwrap_or("").to_string() },
                if kind == "corrections" { r["corrections_vat"].as_str().unwrap_or("").to_string() } else { r["deliveries_vat"].as_str().unwrap_or("").to_string() },
            ]);
        }
        blocks.push(crate::report::Block::Table(t));
        blocks.push(crate::report::Block::Totals(vec![
            vec!["Основа при 20%".into(), data["base20"].as_str().unwrap_or("0.00").to_string()],
            vec!["ДДС при 20%".into(), data["vat20"].as_str().unwrap_or("0.00").to_string()],
            vec!["Основа при 0% (чл.146)".into(), data["base0"].as_str().unwrap_or("0.00").to_string()],
        ]));
    }
    crate::report::pdf(&blocks)
}

pub async fn print(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<PrintQ>) -> Result<axum::response::Response, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let month = q.month.unwrap_or_default();
    let doc = q.doc.unwrap_or_else(|| "protocol".into());
    let kind = q.kind.unwrap_or_else(|| "deliveries".into());
    let bytes = build_pdf(&st.db, company, &month, &kind, &doc).await?;
    let filename = format!("marj-{month}-{doc}-{kind}.pdf");
    Ok(crate::print_sheet::attachment(bytes, "application/pdf", &filename))
}

/// Неиздадени протоколи по чл.117 за ДДС месеца: осчетоводени входящи фактури,
/// изключени от ДДС дневниците, към които няма издаден протокол (09) или
/// митническа декларация (07). Маржът се създава след тях.
pub(crate) async fn unissued_117(db: &Db, company: i32, month: &str) -> Result<i64, ApiError> {
    month_bounds(month)?;
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT i.id FROM invoices i, invoice_extra e, invoice_flags f \
             WHERE i.id = e.id AND i.id = f.id AND i.company_id = {company} AND i.direction = 'in' AND i.status = 'posted' \
             AND e.accounting_month = {} AND f.exclude_vat = 1",
            lit(month)
        ),
    )
    .await?;
    let by_op = invoice_read::qry(
        db,
        &format!(
            "SELECT i.id FROM invoices i, invoice_vat_operation l, vat_operations o, invoice_extra e \
             WHERE i.id = l.id AND l.operation_id = o.id AND i.id = e.id AND i.company_id = {company} \
             AND i.direction = 'in' AND i.status = 'posted' AND e.accounting_month = {} AND o.protocol_117 = 1",
            lit(month)
        ),
    )
    .await?;
    let mut ids: Vec<i32> = rows.iter().map(|r| cell_i32_at(r, 0)).collect();
    for r in &by_op {
        let id = cell_i32_at(r, 0);
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut missing = 0i64;
    for id in ids {
        let issued = invoice_read::qry(
            db,
            &format!(
                "SELECT i.id FROM invoices i, invoice_extra e WHERE i.id = e.id AND i.company_id = {company} \
                 AND i.status = 'posted' AND i.document_type IN ('09', '07') AND e.original_invoice_id = {id}"
            ),
        )
        .await?;
        if issued.is_empty() {
            missing += 1;
        }
    }
    Ok(missing)
}
