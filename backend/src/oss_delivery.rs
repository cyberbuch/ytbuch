//! Справка „OSS доставки“ — регистърът по чл.159г ЗДДС и чл.63в от Регламент
//! 282/2011: OSS отчети и OSS фактури (вкл. известия) за период по ДДС месец.
//! Един ред е една валута; курсът е среден, претеглен по сумите. Под таблицата:
//! справки-декларации по тримесечия, ДДС по 4534 по държави и движение по 4534.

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
use crate::reports_data::Built;
use crate::{api_err, AppState, ApiError};

#[derive(Deserialize, Default, Clone)]
pub struct Filters {
    pub from: Option<String>,
    pub to: Option<String>,
    /// country | country_kind_rate | month | document | line
    pub group: Option<String>,
    pub country: Option<String>,
    pub supply: Option<String>,
    pub rate_kind: Option<String>,
    /// all | reports | invoices
    pub source: Option<String>,
    /// with | without | only
    pub corrections: Option<String>,
}

#[derive(Clone)]
struct Delivery {
    source: String,
    document: String,
    date: String,
    month: String,
    country: String,
    supply: String,
    rate_kind: String,
    rate: String,
    currency: String,
    fx: i128,
    base_fx: i128,
    vat_fx: i128,
    base_eur: i128,
    vat_eur: i128,
    quantity: String,
    order_no: String,
    description: String,
    correction: bool,
    corrected_quarter: String,
}

fn quarter_of(month: &str) -> (i32, i32) {
    let y: i32 = month.get(..4).and_then(|s| s.parse().ok()).unwrap_or(0);
    let m: i32 = month.get(5..7).and_then(|s| s.parse().ok()).unwrap_or(0);
    (y, (m - 1) / 3 + 1)
}

fn qlabel(y: i32, q: i32) -> String {
    format!("{y}-Q{q}")
}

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

async fn deliveries(db: &Db, company: i32, from: &str, to: &str) -> Result<Vec<Delivery>, ApiError> {
    let mut out = Vec::new();
    let reports = invoice_read::qry(
        db,
        &format!(
            "SELECT id, number, report_date, vat_period, correction_of, correction_period FROM oss_reports \
             WHERE company_id = {company} AND status = 'created' AND vat_period >= {} AND vat_period <= {} ORDER BY id",
            lit(&from[..7]), lit(&to[..7])
        ),
    )
    .await?;
    for r in &reports {
        let rid = cell_i32_at(r, 0);
        let month = cell_str(r, 3);
        let mut corrected = String::new();
        let corr_of = cell_i32_at(r, 4);
        if corr_of > 0 {
            let src = invoice_read::qry(db, &format!("SELECT vat_period FROM oss_reports WHERE id = {corr_of}")).await?;
            corrected = src.first().map(|x| cell_str(x, 0)).unwrap_or_default();
        }
        if corrected.is_empty() {
            corrected = cell_str(r, 5);
        }
        let cq = if corrected.is_empty() { String::new() } else { let (y, q) = quarter_of(&corrected); qlabel(y, q) };
        let correction = !cq.is_empty() && cq != { let (y, q) = quarter_of(&month); qlabel(y, q) };
        let lines = invoice_read::qry(
            db,
            &format!(
                "SELECT country, supply_kind, rate_kind, rate, currency, fx_rate, base_fx, vat_fx, base_eur, vat_eur, quantity, order_no, description, delivery_date \
                 FROM oss_report_lines WHERE report_id = {rid} ORDER BY line_no, id"
            ),
        )
        .await?;
        for l in &lines {
            out.push(Delivery {
                source: "report".into(),
                document: cell_str(r, 1),
                date: {
                    let d = cell_str(l, 13);
                    if d.is_empty() { cell_str(r, 2) } else { d }
                },
                month: month.clone(),
                country: cell_str(l, 0),
                supply: cell_str(l, 1),
                rate_kind: cell_str(l, 2),
                rate: cell_str(l, 3),
                currency: cell_str(l, 4),
                fx: dec::or0(&cell_str(l, 5)),
                base_fx: dec::or0(&cell_str(l, 6)),
                vat_fx: dec::or0(&cell_str(l, 7)),
                base_eur: dec::or0(&cell_str(l, 8)),
                vat_eur: dec::or0(&cell_str(l, 9)),
                quantity: cell_str(l, 10),
                order_no: cell_str(l, 11),
                description: cell_str(l, 12),
                correction,
                corrected_quarter: cq.clone(),
            });
        }
    }
    let invoices = invoice_read::qry(
        db,
        &format!(
            "SELECT i.id, i.number, i.issue_date, i.document_type, i.currency, e.accounting_month, o.country, o.supply_kind, o.rate_kind, o.quarter, e.currency_rate \
             FROM invoices i, invoice_oss o, invoice_extra e WHERE i.id = o.id AND i.id = e.id AND i.company_id = {company} \
             AND i.status = 'posted' AND i.direction = 'out' AND e.accounting_month >= {} AND e.accounting_month <= {} ORDER BY i.id",
            lit(&from[..7]), lit(&to[..7])
        ),
    )
    .await?;
    for r in &invoices {
        let id = cell_i32_at(r, 0);
        let dtype = cell_str(r, 3);
        let month = cell_str(r, 5);
        let cq = cell_str(r, 9);
        let correction = !cq.is_empty() && parse_quarter(&cq).map(|(y, q)| (y, q) != quarter_of(&month)).unwrap_or(false);
        let lines = invoice_read::qry(
            db,
            &format!("SELECT net_amount, vat_amount, vat_rate, quantity, description FROM invoice_lines WHERE invoice_id = {id} ORDER BY id"),
        )
        .await?;
        let fx = {
            let r = dec::or0(&cell_str(r, 10));
            if r > 0 { r } else { dec::or0("1") }
        };
        for l in &lines {
            let base = dec::or0(&invoice_money::amount_for_doc(&dtype, &cell_str(l, 0)));
            let vat = dec::or0(&invoice_money::amount_for_doc(&dtype, &cell_str(l, 1)));
            out.push(Delivery {
                source: "invoice".into(),
                document: cell_str(r, 1),
                date: cell_str(r, 2),
                month: month.clone(),
                country: cell_str(r, 6),
                supply: cell_str(r, 7),
                rate_kind: cell_str(r, 8),
                rate: cell_str(l, 2),
                currency: cell_str(r, 4),
                fx,
                base_fx: base,
                vat_fx: vat,
                base_eur: dec::or0(&dec::money(dec::mul(base, fx).unwrap_or(0))),
                vat_eur: dec::or0(&dec::money(dec::mul(vat, fx).unwrap_or(0))),
                quantity: cell_str(l, 3),
                order_no: String::new(),
                description: cell_str(l, 4),
                correction,
                corrected_quarter: cq.clone(),
            });
        }
    }
    Ok(out)
}

fn keep(d: &Delivery, f: &Filters) -> bool {
    if let Some(c) = f.country.as_deref().filter(|s| !s.is_empty()) {
        if !d.country.eq_ignore_ascii_case(c) {
            return false;
        }
    }
    if let Some(s) = f.supply.as_deref().filter(|s| !s.is_empty()) {
        if d.supply != s {
            return false;
        }
    }
    if let Some(k) = f.rate_kind.as_deref().filter(|s| !s.is_empty()) {
        if d.rate_kind != k {
            return false;
        }
    }
    match f.source.as_deref().unwrap_or("all") {
        "reports" if d.source != "report" => return false,
        "invoices" if d.source != "invoice" => return false,
        _ => {}
    }
    match f.corrections.as_deref().unwrap_or("with") {
        "without" if d.correction => return false,
        "only" if !d.correction => return false,
        _ => {}
    }
    true
}

fn group_key(d: &Delivery, group: &str) -> String {
    match group {
        "country_kind_rate" => format!("{}|{}|{}|{}", d.country, d.supply, d.rate_kind, d.rate),
        "month" => d.month.clone(),
        "document" => d.document.clone(),
        "line" => format!("{}|{}|{}|{}|{}", d.document, d.date, d.country, d.rate, d.description),
        _ => d.country.clone(),
    }
}

fn group_label(key: &str, group: &str) -> String {
    match group {
        "country_kind_rate" => {
            let p: Vec<&str> = key.split('|').collect();
            let name = oss_rates::find(p.first().copied().unwrap_or("")).map(|c| c.name).unwrap_or("");
            format!("{} {} · {} · {} · {}%", p[0], name, if p[1] == "services" { "услуги" } else { "стоки" }, if p[2] == "reduced" { "намалена" } else { "стандартна" }, p[3])
        }
        "month" => key.to_string(),
        "document" => key.to_string(),
        "line" => key.split('|').collect::<Vec<_>>().join(" · "),
        _ => {
            let name = oss_rates::find(key).map(|c| c.name).unwrap_or("");
            format!("{key} {name}")
        }
    }
}

/// Агрегация: един ред е група + валута.
fn aggregate(items: &[Delivery], group: &str) -> Vec<Value> {
    let mut rows: Vec<Value> = Vec::new();
    for d in items {
        let key = group_key(d, group);
        let found = rows.iter_mut().find(|r| r["key"].as_str() == Some(key.as_str()) && r["currency"].as_str() == Some(d.currency.as_str()));
        match found {
            Some(r) => {
                for (k, v) in [("base_fx", d.base_fx), ("vat_fx", d.vat_fx), ("base_eur", d.base_eur), ("vat_eur", d.vat_eur)] {
                    let cur = dec::or0(r[k].as_str().unwrap_or("0"));
                    r[k] = json!(dec::money(cur + v));
                }
                r["count"] = json!(r["count"].as_i64().unwrap_or(0) + 1);
                let mut rates = r["rates"].as_array().cloned().unwrap_or_default();
                let fx = json!(dec::text(d.fx, 6));
                if !rates.contains(&fx) {
                    rates.push(fx);
                }
                r["rates"] = json!(rates);
            }
            None => rows.push(json!({
                "key": key,
                "label": group_label(&key, group),
                "currency": d.currency,
                "rates": [dec::text(d.fx, 6)],
                "count": 1,
                "base_fx": dec::money(d.base_fx),
                "vat_fx": dec::money(d.vat_fx),
                "base_eur": dec::money(d.base_eur),
                "vat_eur": dec::money(d.vat_eur),
            })),
        }
    }
    for r in rows.iter_mut() {
        let bf = dec::or0(r["base_fx"].as_str().unwrap_or("0"));
        let vf = dec::or0(r["vat_fx"].as_str().unwrap_or("0"));
        let be = dec::or0(r["base_eur"].as_str().unwrap_or("0"));
        let ve = dec::or0(r["vat_eur"].as_str().unwrap_or("0"));
        r["gross_fx"] = json!(dec::money(bf + vf));
        r["gross_eur"] = json!(dec::money(be + ve));
        let gross_fx = bf + vf;
        r["fx_rate"] = json!(if gross_fx == 0 { "1.000000".to_string() } else { dec::text(dec::div(be + ve, gross_fx).unwrap_or(0), 6) });
        r["rate_note"] = json!(if r["rates"].as_array().map(|a| a.len() > 1).unwrap_or(false) { "различни (по дати)" } else { "" });
    }
    rows
}

fn sums(items: &[Delivery]) -> Value {
    let base: i128 = items.iter().map(|d| d.base_eur).sum();
    let vat: i128 = items.iter().map(|d| d.vat_eur).sum();
    json!({
        "base_eur": dec::money(base),
        "vat_eur": dec::money(vat),
        "gross_eur": dec::money(base + vat),
        "count": items.len(),
    })
}

async fn quarters(db: &Db, company: i32, items: &[Delivery]) -> Result<Vec<Value>, ApiError> {
    let mut seen: Vec<(i32, i32)> = Vec::new();
    for d in items {
        let q = quarter_of(&d.month);
        if !seen.contains(&q) {
            seen.push(q);
        }
        if d.correction {
            if let Some(cq) = parse_quarter(&d.corrected_quarter) {
                if !seen.contains(&cq) {
                    seen.push(cq);
                }
            }
        }
    }
    seen.sort();
    let mut out = Vec::new();
    for (y, q) in seen {
        let s = crate::oss_return::status(db, company, y, q).await?;
        let saved = &s["saved"];
        out.push(json!({
            "label": qlabel(y, q),
            "deadline": s["deadline"],
            "state": if saved.is_null() {
                if s["current"]["rows"].as_array().map(|a| a.is_empty()).unwrap_or(true) { "няма доставки" } else { "не е изготвена" }
            } else if s["submitted"].as_bool().unwrap_or(false) {
                "подадена"
            } else if s["stale"].as_bool().unwrap_or(false) {
                "числата са се променили — изгответе я наново"
            } else {
                "изготвена"
            },
            "total_payable": if saved.is_null() { json!("") } else { saved["total_payable"].clone() },
            "submitted_at": if saved.is_null() { json!("") } else { saved["submitted_at"].clone() },
            "incoming_number": if saved.is_null() { json!("") } else { saved["incoming_number"].clone() },
        }));
    }
    Ok(out)
}

/// ДДС по 4534 по тримесечие и държава: начислено, намалено, нето, декларирано.
async fn vat_by_country(db: &Db, company: i32, items: &[Delivery]) -> Result<Vec<Value>, ApiError> {
    let mut rows: Vec<Value> = Vec::new();
    for d in items {
        let (y, q) = quarter_of(&d.month);
        let label = qlabel(y, q);
        let found = rows.iter_mut().find(|r| r["quarter"].as_str() == Some(label.as_str()) && r["country"].as_str() == Some(d.country.as_str()));
        let (charged, reduced) = if d.vat_eur >= 0 { (d.vat_eur, 0) } else { (0, -d.vat_eur) };
        match found {
            Some(r) => {
                for (k, v) in [("charged", charged), ("reduced", reduced)] {
                    let cur = dec::or0(r[k].as_str().unwrap_or("0"));
                    r[k] = json!(dec::money(cur + v));
                }
            }
            None => rows.push(json!({
                "quarter": label,
                "country": d.country,
                "country_name": oss_rates::find(&d.country).map(|c| c.name).unwrap_or(""),
                "charged": dec::money(charged),
                "reduced": dec::money(reduced),
            })),
        }
    }
    for r in rows.iter_mut() {
        let charged = dec::or0(r["charged"].as_str().unwrap_or("0"));
        let reduced = dec::or0(r["reduced"].as_str().unwrap_or("0"));
        let net = charged - reduced;
        r["net"] = json!(dec::money(net));
        let label = r["quarter"].as_str().unwrap_or("");
        let (y, q) = parse_quarter(label).unwrap_or((0, 0));
        let declared = if y > 0 {
            let s = crate::oss_return::status(db, company, y, q).await?;
            if s["saved"].is_null() {
                None
            } else {
                let data = &s["saved"]["data"];
                data["balances"].as_array().and_then(|a| a.iter().find(|b| b["country"].as_str() == r["country"].as_str()))
                    .map(|b| dec::or0(b["vat_eur"].as_str().unwrap_or("0")))
            }
        } else {
            None
        };
        match declared {
            Some(v) => {
                r["declared"] = json!(dec::money(v));
                r["difference"] = json!(dec::money(net - v));
                r["note"] = json!(if net - v != 0 { "курсова разлика" } else { "" });
            }
            None => {
                r["declared"] = json!("");
                r["difference"] = json!("");
                r["note"] = json!("тримесечието още тече");
            }
        }
        if net < 0 {
            r["note"] = json!(format!("{}не намалява сумата за плащане (част 5)", if r["note"].as_str().unwrap_or("").is_empty() { "" } else { "· " }));
        }
    }
    Ok(rows)
}

/// Движение по сметка 4534 за периода.
async fn account_movement(db: &Db, company: i32, from: &str, to: &str) -> Result<Value, ApiError> {
    let acc = invoice_read::qry(db, &format!("SELECT id FROM accounts WHERE company_id = {company} AND number = {}", lit(oss::VAT_ACCOUNT))).await?;
    let Some(a) = acc.first() else {
        return Ok(json!({"opening": "0.00", "oss_net": "0.00", "other_debit": "0.00", "other_credit": "0.00", "closing": "0.00"}));
    };
    let aid = cell_i32_at(a, 0);
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT j.entry_date, j.document_type, l.direction, l.amount, j.document_id FROM journal_lines l, journal_entries j \
             WHERE l.entry_id = j.id AND l.account_id = {aid} AND j.company_id = {company} ORDER BY j.entry_date, j.id, l.id"
        ),
    )
    .await?;
    let oss_invoices = invoice_read::qry(db, "SELECT id FROM invoice_oss").await?;
    let oss_ids: Vec<i32> = oss_invoices.iter().map(|r| cell_i32_at(r, 0)).collect();
    let mut opening = 0i128;
    let mut oss_net = 0i128;
    let mut other_debit = 0i128;
    let mut other_credit = 0i128;
    for r in &rows {
        let date = cell_str(r, 0);
        let dtype = cell_str(r, 1);
        let amount = dec::or0(&cell_str(r, 3));
        let signed = if cell_str(r, 2) == "credit" { amount } else { -amount };
        if date.as_str() < from {
            opening += signed;
        } else if date.as_str() <= to {
            let is_oss = dtype == "oss_report" || oss_ids.contains(&cell_i32_at(r, 4));
            if is_oss {
                oss_net += signed;
            } else if signed < 0 {
                other_debit += -signed;
            } else {
                other_credit += signed;
            }
        }
    }
    let closing = opening + oss_net - other_debit + other_credit;
    Ok(json!({
        "opening": dec::money(opening),
        "oss_net": dec::money(oss_net),
        "other_debit": dec::money(other_debit),
        "other_credit": dec::money(other_credit),
        "closing": dec::money(closing),
    }))
}

async fn warnings(db: &Db, company: i32, from: &str, to: &str) -> Result<Vec<String>, ApiError> {
    let mut out = Vec::new();
    let mut y: i32 = from[..4].parse().unwrap_or(2026);
    let mut m: i32 = from[5..7].parse().unwrap_or(1);
    let end_y: i32 = to[..4].parse().unwrap_or(y);
    let end_m: i32 = to[5..7].parse().unwrap_or(m);
    while (y, m) <= (end_y, end_m) {
        let month = format!("{y}-{m:02}");
        let s = crate::oss_decl::month_status(db, company, &month).await?;
        if s["drafts"].as_i64().unwrap_or(0) > 0 {
            out.push(format!("{month}: има незавършена OSS чернова"));
        }
        let expected = dec::or0(s["expected_base"].as_str().unwrap_or("0"));
        if expected != 0 && s["declaration"].is_null() {
            out.push(format!("{month}: OSS доставките не са декларирани в дневника (вид 81)"));
        } else if !s["declaration"].is_null() && !s["matches"].as_bool().unwrap_or(false) {
            out.push(format!("{month}: декларираното не съвпада с OSS отчетите — изтрийте документа и го създайте наново"));
        }
        m += 1;
        if m > 12 {
            m = 1;
            y += 1;
        }
    }
    Ok(out)
}

pub(crate) async fn sheet(st: &AppState, company: i32, f: &Filters) -> Result<Built, ApiError> {
    let from = f.from.clone().unwrap_or_default();
    let to = f.to.clone().unwrap_or_default();
    let all = deliveries(&st.db, company, &from, &to).await?;
    let items: Vec<Delivery> = all.into_iter().filter(|d| keep(d, f)).collect();
    let group = f.group.clone().unwrap_or_else(|| "country".into());
    let rows = aggregate(&items, &group);
    let totals = sums(&items);
    let by_source = json!({
        "reports": sums(&items.iter().filter(|d| d.source == "report").cloned().collect::<Vec<_>>()),
        "invoices": sums(&items.iter().filter(|d| d.source == "invoice").cloned().collect::<Vec<_>>()),
        "corrections": sums(&items.iter().filter(|d| d.correction).cloned().collect::<Vec<_>>()),
    });
    let mut currencies: Vec<Value> = Vec::new();
    for d in &items {
        match currencies.iter_mut().find(|c| c["currency"].as_str() == Some(d.currency.as_str())) {
            Some(c) => {
                for (k, v) in [("base_fx", d.base_fx), ("vat_fx", d.vat_fx), ("base_eur", d.base_eur), ("vat_eur", d.vat_eur)] {
                    let cur = dec::or0(c[k].as_str().unwrap_or("0"));
                    c[k] = json!(dec::money(cur + v));
                }
            }
            None => currencies.push(json!({
                "currency": d.currency,
                "base_fx": dec::money(d.base_fx),
                "vat_fx": dec::money(d.vat_fx),
                "base_eur": dec::money(d.base_eur),
                "vat_eur": dec::money(d.vat_eur),
            })),
        }
    }
    let quarters = quarters(&st.db, company, &items).await?;
    let by_country = vat_by_country(&st.db, company, &items).await?;
    let movement = account_movement(&st.db, company, &from, &to).await?;
    let warns = warnings(&st.db, company, &from, &to).await?;
    let mut grid: Vec<Vec<String>> = vec![vec![
        "Група".into(), "Валута".into(), "Основа (валута)".into(), "ДДС (валута)".into(), "Общо (валута)".into(),
        "Курс".into(), "Основа (EUR)".into(), "ДДС (EUR)".into(), "Общо (EUR)".into(),
    ]];
    for r in &rows {
        grid.push(vec![
            r["label"].as_str().unwrap_or("").to_string(),
            r["currency"].as_str().unwrap_or("").to_string(),
            r["base_fx"].as_str().unwrap_or("").to_string(),
            r["vat_fx"].as_str().unwrap_or("").to_string(),
            r["gross_fx"].as_str().unwrap_or("").to_string(),
            r["fx_rate"].as_str().unwrap_or("").to_string(),
            r["base_eur"].as_str().unwrap_or("").to_string(),
            r["vat_eur"].as_str().unwrap_or("").to_string(),
            r["gross_eur"].as_str().unwrap_or("").to_string(),
        ]);
    }
    let truncated = rows.len() > 1000;
    if truncated {
        grid.truncate(1001);
        grid.push(vec!["над 1000 реда — използвайте Excel".into()]);
    }
    grid.push(vec![
        "Общо (EUR)".into(), String::new(), String::new(), String::new(), String::new(), String::new(),
        totals["base_eur"].as_str().unwrap_or("0.00").to_string(),
        totals["vat_eur"].as_str().unwrap_or("0.00").to_string(),
        totals["gross_eur"].as_str().unwrap_or("0.00").to_string(),
    ]);
    let body = json!({
        "kind": "oss_deliveries",
        "from": from,
        "to": to,
        "group": group,
        "rows": rows,
        "totals": totals,
        "by_source": by_source,
        "currencies": currencies,
        "quarters": quarters,
        "vat_by_country": by_country,
        "account_movement": movement,
        "warnings": warns,
        "truncated": truncated,
        "note": "Сумите в EUR са както са осчетоводени — по курса за датата на доставката. Справката-декларация превалутира по курса за последния ден на тримесечието.",
    });
    Ok(Built { body, slug: "oss-dostavki".into(), grid })
}

/// Excel с три листа: регистър, справки-декларации, ДДС по държави + 4534.
pub(crate) async fn xlsx(st: &AppState, company: i32, f: &Filters, bg: bool) -> Result<Vec<u8>, ApiError> {
    let built = sheet(st, company, f).await?;
    let mut main = built.grid.clone();
    main.insert(0, vec![format!("OSS доставки {} — {}", f.from.clone().unwrap_or_default(), f.to.clone().unwrap_or_default())]);
    let mut q = vec![vec!["Тримесечие".into(), "Срок".into(), "Състояние".into(), "Сума за плащане".into(), "Дата на подаване".into(), "Вх. №".into()]];
    for r in built.body["quarters"].as_array().unwrap_or(&Vec::new()) {
        q.push(vec![
            r["label"].as_str().unwrap_or("").to_string(),
            r["deadline"].as_str().unwrap_or("").to_string(),
            r["state"].as_str().unwrap_or("").to_string(),
            r["total_payable"].as_str().unwrap_or("").to_string(),
            r["submitted_at"].as_str().unwrap_or("").to_string(),
            r["incoming_number"].as_str().unwrap_or("").to_string(),
        ]);
    }
    let mut v = vec![vec!["Тримесечие".into(), "Държава".into(), "Начислено".into(), "Намалено".into(), "Нето осчетоводено".into(), "Декларирано — част 4".into(), "Разлика".into(), "Бележка".into()]];
    for r in built.body["vat_by_country"].as_array().unwrap_or(&Vec::new()) {
        v.push(vec![
            r["quarter"].as_str().unwrap_or("").to_string(),
            format!("{} {}", r["country"].as_str().unwrap_or(""), r["country_name"].as_str().unwrap_or("")),
            r["charged"].as_str().unwrap_or("").to_string(),
            r["reduced"].as_str().unwrap_or("").to_string(),
            r["net"].as_str().unwrap_or("").to_string(),
            r["declared"].as_str().unwrap_or("").to_string(),
            r["difference"].as_str().unwrap_or("").to_string(),
            r["note"].as_str().unwrap_or("").to_string(),
        ]);
    }
    let m = &built.body["account_movement"];
    v.push(vec![]);
    v.push(vec!["Сметка 4534 за периода".into()]);
    for (k, label) in [("opening", "Начално салдо"), ("oss_net", "+ нето от OSS документите"), ("other_debit", "− Дт от други документи"), ("other_credit", "+ Кт от други документи"), ("closing", "Крайно салдо")] {
        v.push(vec![label.into(), m[k].as_str().unwrap_or("0.00").to_string()]);
    }
    Ok(crate::reports_sheet::xlsx_multi(
        &[
            ("OSS доставки".to_string(), main),
            ("Справки-декларации".to_string(), q),
            ("ДДС по държави".to_string(), v),
        ],
        bg,
    ))
}

pub async fn index(State(st): State<AppState>, headers: HeaderMap, Query(f): Query<Filters>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    if !oss::enabled(&st.db, company).await {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS режимът в Съюза не е включен в настройките на фирмата"));
    }
    let from = f.from.clone().unwrap_or_default();
    let to = f.to.clone().unwrap_or_default();
    if from.len() != 10 || to.len() != 10 {
        return Err(api_err(StatusCode::BAD_REQUEST, "from и to са задължителни (YYYY-MM-DD)"));
    }
    Ok(Json(sheet(&st, company, &f).await?.body))
}