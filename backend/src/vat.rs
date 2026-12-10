//! ДДС дневници и файл за НАП. Източникът е дневникът на активната фирма.
//! Ставките идват от редовете на фактурата. Ръчен запис без фактура е 20% или без ДДС.

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::Value;

use crate::db::{cell_i32_at, cell_str, lit, Row};
use crate::form::{active_or_one, auth_sub};
use crate::invoice_money::cents;
use crate::invoice_read;
use crate::vat_files::{self, deklar, pok_line, pro_line};
use crate::vat_fmt::{self, PeriodBad};
use crate::vat_line::{self, Cells, Line};
use crate::{api_err, AppState, ApiError};

#[derive(Deserialize, Default)]
pub(crate) struct PeriodQ {
    pub period: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
}

struct Co {
    name: String,
    vat: String,
    submitter: String,
    branch: String,
    street: String,
    city: String,
    post: String,
    decl_egn: String,
    decl_name: String,
    quality: String,
}

pub(crate) struct Pack {
    pub(crate) body: Value,
    pub(crate) pok: Vec<u8>,
    pub(crate) pro: Vec<u8>,
    pub(crate) dek: Vec<u8>,
    pub(crate) vies: Vec<u8>,
    pub(crate) period_nap: String,
}

fn period_err(raw: &str) -> ApiError {
    if raw.trim().is_empty() {
        api_err(StatusCode::BAD_REQUEST, "period е задължителен (YYYY-MM)")
    } else {
        api_err(StatusCode::BAD_REQUEST, "period трябва да е YYYY-MM или YYYYMM")
    }
}

async fn company(st: &AppState, id: i32) -> Result<Co, ApiError> {
    let rows = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT name, vat_number, accountant_name, accountant_egn, authorized_person_name, authorized_person_egn, manager_name, manager_egn, vat_branch_number, \
             city, post_code, street_name, building_number, address_building, additional_address_detail \
             FROM companies WHERE id = {id}"
        ),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::INTERNAL_SERVER_ERROR, "няма фирма за ДДС"));
    };
    let vat = vat_fmt::with_bg(&cell_str(row, 1));
    let (decl_egn, decl_name, quality) = vat_files::declarant(
        &cell_str(row, 3),
        &cell_str(row, 2),
        &cell_str(row, 5),
        &cell_str(row, 4),
        &cell_str(row, 7),
        &cell_str(row, 6),
    );
    let street = street_of(&cell_str(row, 11), &cell_str(row, 12), &cell_str(row, 14));
    Ok(Co {
        name: cell_str(row, 0),
        submitter: vat_files::submitter(
            &cell_str(row, 3),
            &cell_str(row, 2),
            &cell_str(row, 5),
            &cell_str(row, 4),
            &cell_str(row, 7),
            &cell_str(row, 6),
        ),
        branch: cell_str(row, 8),
        street,
        city: cell_str(row, 9),
        post: cell_str(row, 10),
        decl_egn,
        decl_name,
        quality,
        vat,
    })
}

fn street_of(street: &str, number: &str, extra: &str) -> String {
    let mut out = street.trim().to_string();
    let n = number.trim();
    if !n.is_empty() {
        if !out.is_empty() {
            out.push_str(" № ");
        }
        out.push_str(n);
    }
    let e = extra.trim();
    if !e.is_empty() {
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(e);
    }
    out
}

fn vies_vin(raw: &str) -> Option<String> {
    let v = raw.trim().to_ascii_uppercase();
    let b = v.as_bytes();
    if b.len() < 3 || b.len() > 15 {
        return None;
    }
    if !b[..2].iter().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    if v.starts_with("BG") {
        return None;
    }
    Some(v)
}

fn sums(rows: &[Row]) -> (i64, i64) {
    let mut total = 0i64;
    let mut vat = 0i64;
    for row in rows {
        if cell_str(row, 0) == "debit" {
            total += cents(&cell_str(row, 1)).unwrap_or(0);
        }
        vat += cents(&cell_str(row, 2)).unwrap_or(0);
    }
    (total, vat)
}

/// Курс към основната валута: 1_000_000, когато няма превалутиране.
async fn fx_factor(st: &AppState, company: i32, currency: &str, rate: &str) -> i128 {
    let cur = currency.trim().to_ascii_uppercase();
    if cur.is_empty() {
        return 1_000_000;
    }
    let rows = invoice_read::qry(&st.db, &format!("SELECT currency FROM companies WHERE id = {company}"))
        .await
        .unwrap_or_default();
    let base = rows.first().map(|r| cell_str(r, 0)).unwrap_or_else(|| "EUR".into());
    let base = if base.trim().is_empty() { "EUR".to_string() } else { base.trim().to_ascii_uppercase() };
    if cur == base {
        return 1_000_000;
    }
    let r = crate::dec::or0(rate);
    if r <= 0 {
        return 1_000_000;
    }
    crate::dec::div(crate::dec::or0("1"), r).unwrap_or(1_000_000)
}

fn conv_cents(v: i64, factor: i128) -> i64 {
    if factor == 1_000_000 {
        return v;
    }
    let d = v as i128 * 10_000;
    let r = crate::dec::mul(d, factor).unwrap_or(d);
    let unit = 10_000i128;
    let rounded = if r >= 0 { (r + unit / 2) / unit } else { -((-r + unit / 2) / unit) };
    rounded as i64
}

async fn overlay(st: &AppState, company: i32, ln: &mut Line, inv_id: i32) -> Result<(), ApiError> {
    let head = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT issue_date, direction, document_type, net_amount, vat_amount, currency FROM invoices WHERE id = {inv_id} AND company_id = {company}"
        ),
    )
    .await?;
    let Some(head) = head.first() else {
        return Ok(());
    };
    let issue = cell_str(head, 0);
    if !issue.is_empty() {
        ln.doc_date = issue;
    }
    let dir = cell_str(head, 1);
    let dtype = cell_str(head, 2);
    let rate_row = invoice_read::qry(&st.db, &format!("SELECT currency_rate FROM invoice_extra WHERE id = {inv_id}"))
        .await
        .unwrap_or_default();
    let rate = rate_row.first().map(|r| cell_str(r, 0)).unwrap_or_default();
    let factor = fx_factor(st, company, &cell_str(head, 5), &rate).await;
    let inv_net = conv_cents(cents(&cell_str(head, 3)).unwrap_or(0), factor);
    let inv_vat = conv_cents(cents(&cell_str(head, 4)).unwrap_or(0), factor);
    let flags = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT vat_article, customs_statistical, customs_duty, customs_vat FROM invoice_flags WHERE id = {inv_id}"
        ),
    )
    .await?;
    let (vat_art, c_stat, c_duty, c_vat) = match flags.first() {
        Some(f) => (
            cell_str(f, 0),
            cents(&cell_str(f, 1)).unwrap_or(0),
            cents(&cell_str(f, 2)).unwrap_or(0),
            cents(&cell_str(f, 3)).unwrap_or(0),
        ),
        None => (String::new(), 0, 0, 0),
    };
    if dtype == "09" && !vat_art.trim().is_empty() {
        ln.goods = format!("Протокол по {} от ЗДДС", vat_art.trim());
    }
    if dtype == "07" && (c_stat > 0 || c_duty > 0 || c_vat > 0) {
        ln.reset_amounts();
        let base = if c_stat + c_duty > 0 { c_stat + c_duty } else { inv_net };
        let vat = if c_vat > 0 { c_vat } else { inv_vat };
        if ln.cp_vat.is_empty() {
            ln.cp_vat = "999999999".into();
        }
        if ln.goods.is_empty() {
            ln.goods = "Внос по митническа декларация".into();
        }
        ln.add_purch(base, vat);
        return Ok(());
    }
    let extra = invoice_read::qry(
        &st.db,
        &format!("SELECT vat_exemption_reason, margin_kind FROM invoice_extra WHERE id = {inv_id}"),
    )
    .await?;
    let ex = extra.first().map(|r| cell_str(r, 0)).unwrap_or_default();
    let margin = extra.first().map(|r| cell_str(r, 1)).unwrap_or_default();
    if margin == "sale" || margin == "sale_export" {
        // фактурата по маржа влиза в дневника без основа и данък (чл.89 ППЗДДС)
        ln.reset_amounts();
        return Ok(());
    }
    if margin == "purchase_no_doc" {
        ln.margin_excluded = true;
        ln.reset_amounts();
        return Ok(());
    }
    if crate::oss_invoice::load(&st.db, inv_id).await?.is_oss() {
        ln.oss_excluded = true;
        ln.reset_amounts();
        return Ok(());
    }
    let lines = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT description, net_amount, vat_amount, vat_rate, id FROM invoice_lines WHERE invoice_id = {inv_id} ORDER BY id"
        ),
    )
    .await?;
    if lines.is_empty() {
        if dir == "in" && dtype == "09" {
            ln.reset_amounts();
            if ln.kind == "sales" {
                ln.add_vop_sale(inv_net, inv_vat);
            } else {
                ln.add_purch(inv_net, inv_vat);
            }
        }
        return Ok(());
    }
    ln.reset_amounts();
    let mut with_op = 0;
    let mut nonzero = 0;
    for (i, row) in lines.iter().enumerate() {
        let goods = cell_str(row, 0);
        if i == 0 && !goods.is_empty() && (dtype != "09" || vat_art.trim().is_empty()) {
            ln.goods = goods;
        }
        let base = conv_cents(cents(&cell_str(row, 1)).unwrap_or(0), factor);
        let vat = conv_cents(cents(&cell_str(row, 2)).unwrap_or(0), factor);
        let rate = vat_fmt::rate_kind(&cell_str(row, 3));
        let op_id = crate::vat_operations::line_operation(&st.db, cell_i32_at(row, 4)).await;
        if op_id > 0 {
            let op = crate::vat_operations::get(&st.db, company, op_id).await?;
            let code = op["vat_code"].as_i64().unwrap_or(0) as i32;
            with_op += 1;
            if code != 0 {
                nonzero += 1;
            }
            if ln.kind == "sales" {
                ln.add_sale_code(code, base, vat);
            } else {
                ln.add_purch_code(code, base, vat);
            }
            continue;
        }
        if ln.kind == "sales" {
            if dir == "in" && dtype == "09" {
                ln.add_vop_sale(base, vat);
            } else {
                ln.add_sale(base, vat, rate, &ex);
            }
        } else {
            ln.add_purch(base, vat);
        }
    }
    if with_op > 0 && nonzero == 0 {
        ln.op_excluded = true;
    }
    Ok(())
}

async fn one_line(st: &AppState, company: i32, row: &Row, kind: &str) -> Result<Line, ApiError> {
    let id = cell_i32_at(row, 0);
    let jl = invoice_read::qry(
        &st.db,
        &format!("SELECT direction, amount, vat_amount FROM journal_lines WHERE entry_id = {id}"),
    )
    .await?;
    let (total, vat) = sums(&jl);
    let mut ln = Line::from_totals(kind, total - vat, vat);
    ln.doc_type = vat_fmt::doc_type(&cell_str(row, 3));
    ln.doc_no = cell_str(row, 5);
    let mut dd = cell_str(row, 10);
    if dd.is_empty() {
        dd = cell_str(row, 2);
    }
    ln.doc_date = dd;
    ln.cp_name = cell_str(row, 9);
    ln.goods = cell_str(row, 6);
    if cell_str(row, 3) == crate::oss_decl::DOC_TYPE {
        if let Some(m) = crate::oss_decl::register_line(&st.db, company, id).await? {
            let mut ol = Line::empty("sales");
            ol.doc_type = "81".into();
            ol.doc_no = m["number"].as_str().unwrap_or("").to_string();
            ol.doc_date = ln.doc_date.clone();
            ol.cp_name = ln.cp_name.clone();
            ol.goods = "OSS продажби — отчет по чл.119, ал.5 ЗДДС".into();
            ol.add_oss(m["base"].as_i64().unwrap_or(0));
            return Ok(ol);
        }
    }
    if cell_str(row, 3) == "margin_protocol" {
        if let Some(m) = crate::vat_margin::register_line(&st.db, company, id).await? {
            let mut ml = Line::empty("sales");
            ml.doc_type = "09".into();
            ml.doc_no = m["number"].as_str().unwrap_or("").to_string();
            ml.doc_date = ln.doc_date.clone();
            let co = invoice_read::qry(&st.db, &format!("SELECT name, vat_number FROM companies WHERE id = {company}")).await?;
            if let Some(c) = co.first() {
                ml.cp_name = cell_str(c, 0);
                ml.cp_vat = vat_fmt::with_bg(&cell_str(c, 1));
            }
            ml.goods = "Протокол по чл.90 ППЗДДС (марж)".into();
            let b20 = m["base20"].as_i64().unwrap_or(0);
            let v20 = m["vat20"].as_i64().unwrap_or(0);
            let b0 = m["base0"].as_i64().unwrap_or(0);
            ml.add_sale(b20, v20, "20", "");
            ml.add_sale(b0, 0, "0", "MARGIN-146");
            return Ok(ml);
        }
    }
    let cp = cell_i32_at(row, 8);
    if cp > 0 {
        let cps = invoice_read::qry(
            &st.db,
            &format!("SELECT vat_number, eik FROM counterparts WHERE id = {cp} AND company_id = {company}"),
        )
        .await?;
        if let Some(c) = cps.first() {
            ln.cp_vat = vat_fmt::cp_ident(&cell_str(c, 0), &cell_str(c, 1));
        }
    } else if ln.doc_type == "07" {
        ln.cp_vat = "999999999".into();
    }
    let doc_id = cell_i32_at(row, 4);
    if doc_id > 0 {
        overlay(st, company, &mut ln, doc_id).await?;
    }
    ln.apply_credit();
    Ok(ln)
}

async fn load_manual(st: &AppState, company_id: i32, period: &str, cells: &mut vat_line::Cells) -> Result<(), ApiError> {
    let rows = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT cell_33, cell_70, cell_71, cell_80, cell_81, cell_82 FROM vat_manual WHERE company_id = {company_id} AND period = {}",
            lit(period)
        ),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Ok(());
    };
    let c33 = cell_str(row, 0);
    cells.m33 = if c33.trim().is_empty() { "0.00".into() } else { c33 };
    cells.m70 = cents(&cell_str(row, 1)).unwrap_or(0);
    cells.m71 = cents(&cell_str(row, 2)).unwrap_or(0);
    cells.m80 = cents(&cell_str(row, 3)).unwrap_or(0);
    cells.m81 = cents(&cell_str(row, 4)).unwrap_or(0);
    cells.m82 = cents(&cell_str(row, 5)).unwrap_or(0);
    Ok(())
}

fn money_field(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Result<String, ApiError> {
    let raw = obj
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .replace(',', ".");
    if raw.is_empty() {
        return Ok("0.00".into());
    }
    match cents(&raw) {
        Some(c) => Ok(crate::invoice_money::money(c)),
        None => Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("{key} трябва да е сума"),
        )),
    }
}

fn coef_field(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Result<String, ApiError> {
    let raw = obj
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .replace(',', ".");
    if raw.is_empty() {
        return Ok("0.00".into());
    }
    match raw.parse::<f64>() {
        Ok(v) if (0.0..=1.0).contains(&v) => Ok(format!("{v:.2}")),
        _ => Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("{key} трябва да е коефициент между 0 и 1"),
        )),
    }
}

pub async fn manual_save(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PeriodQ>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let sub = auth_sub(&st, &headers)?;
    let company_id = active_or_one(&st, &sub).await?;
    let period = match vat_fmt::parse_period(q.period.as_deref().unwrap_or("")) {
        Ok(p) => p,
        Err(_) => return Err(period_err(q.period.as_deref().unwrap_or(""))),
    };
    let obj = body.as_object().cloned().ok_or_else(|| {
        api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалидно тяло")
    })?;
    let c33 = coef_field(&obj, "cell_33")?;
    let c70 = money_field(&obj, "cell_70")?;
    let c71 = money_field(&obj, "cell_71")?;
    let c80 = money_field(&obj, "cell_80")?;
    let c81 = money_field(&obj, "cell_81")?;
    let c82 = money_field(&obj, "cell_82")?;
    let existing = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT id FROM vat_manual WHERE company_id = {company_id} AND period = {}",
            lit(&period.iso)
        ),
    )
    .await?;
    if let Some(row) = existing.first() {
        let id = cell_i32_at(row, 0);
        invoice_read::exe(
            &st.db,
            &format!(
                "UPDATE vat_manual SET cell_33 = {}, cell_70 = {}, cell_71 = {}, cell_80 = {}, cell_81 = {}, cell_82 = {} WHERE id = {id}",
                lit(&c33), lit(&c70), lit(&c71), lit(&c80), lit(&c81), lit(&c82)
            ),
        )
        .await?;
    } else {
        let id = st.db.next_id("vat_manual").await.map_err(|e| {
            api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
        })?;
        invoice_read::exe(
            &st.db,
            &format!(
                "INSERT INTO vat_manual (id, company_id, period, cell_33, cell_70, cell_71, cell_80, cell_81, cell_82) VALUES ({id}, {company_id}, {}, {}, {}, {}, {}, {}, {})",
                lit(&period.iso), lit(&c33), lit(&c70), lit(&c71), lit(&c80), lit(&c81), lit(&c82)
            ),
        )
        .await?;
    }
    let packed = collect(&st, company_id, &period).await?;
    Ok(Json(packed.body))
}

async fn collect(st: &AppState, company_id: i32, period: &vat_fmt::Period) -> Result<Pack, ApiError> {
    let co = company(st, company_id).await?;
    let mut rows = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT id, company_id, entry_date, document_type, document_id, document_number, description, vat_type, counterpart_id, counterpart_name, document_date, vat_period FROM journal_entries WHERE vat_period = {} AND company_id = {}",
            lit(&period.iso),
            company_id
        ),
    )
    .await?;
    rows.sort_by(|a, b| {
        cell_str(a, 2)
            .cmp(&cell_str(b, 2))
            .then(cell_i32_at(a, 0).cmp(&cell_i32_at(b, 0)))
    });
    let mut cells = Cells::default();
    let mut purchases = Vec::new();
    let mut sales = Vec::new();
    let mut pok = Vec::new();
    let mut pro = Vec::new();
    let mut vies_map: std::collections::HashMap<String, (i64, i64, i64)> = std::collections::HashMap::new();
    for row in &rows {
        let vt = cell_str(row, 7);
        // Протоколът по чл.117 (ВОП на стоки и материали, услуги) се самоначислява
        // и влиза и в двата дневника: покупки с данъчен кредит, продажби с начислен ДДС.
        let kinds: Vec<&str> = match vt.as_str() {
            "purchase" => vec!["purchase"],
            "sales" => vec!["sales"],
            "both" => vec!["purchase", "sales"],
            _ => continue,
        };
        let owner = cell_i32_at(row, 1);
        if owner != 0 && owner != company_id {
            continue;
        }
        for kind in kinds {
        let ln = one_line(st, company_id, row, kind).await?;
        let id = cell_i32_at(row, 0);
        if ln.margin_excluded || ln.oss_excluded || ln.op_excluded {
            continue;
        }
        if kind == "purchase" {
            let n = cells.purch_n + 1;
            cells.add(&ln);
            purchases.push(ln.to_json(id, n as i32));
            pok.extend(pok_line(&co.vat, &period.nap, &co.branch, n, &ln));
        } else {
            let n = cells.sales_n + 1;
            if let Some(vin) = vies_vin(&ln.cp_vat) {
                let e = vies_map.entry(vin).or_insert((0, 0, 0));
                e.0 += ln.s_vod;
                e.1 += ln.s_tri;
                e.2 += ln.s_svc;
            }
            cells.add(&ln);
            sales.push(ln.to_json(id, n as i32));
            pro.extend(pro_line(&co.vat, &period.nap, &co.branch, n, &ln));
        }
        }
    }
    cells.finish();
    load_manual(st, company_id, &period.iso, &mut cells).await?;
    let mut vies_parties: Vec<vat_files::ViesParty> = vies_map
        .into_iter()
        .filter(|(_, (k3, k4, k5))| *k3 != 0 || *k4 != 0 || *k5 != 0)
        .map(|(vin, (k3, k4, k5))| vat_files::ViesParty { vin, k3, k4, k5 })
        .collect();
    vies_parties.sort_by(|a, b| a.vin.cmp(&b.vin));
    let mm = &period.nap[4..6];
    let yyyy = &period.nap[..4];
    let vies = vat_files::vies_txt(
        &vat_files::ViesHead {
            vat: co.vat.clone(),
            name: co.name.clone(),
            street: co.street.clone(),
            decl_egn: co.decl_egn.clone(),
            decl_name: co.decl_name.clone(),
            decl_city: co.city.clone(),
            decl_post: co.post.clone(),
            decl_street: co.street.clone(),
            quality: co.quality.clone(),
        },
        &format!("{mm}/{yyyy}"),
        &vies_parties,
    );
    let vies_rows: Vec<Value> = vies_parties
        .iter()
        .map(|p| {
            serde_json::json!({
                "vat_number": p.vin,
                "country": &p.vin[..2],
                "base_vod": crate::invoice_money::money(p.k3),
                "base_tri": crate::invoice_money::money(p.k4),
                "base_services": crate::invoice_money::money(p.k5),
                "total": crate::invoice_money::money(p.k3 + p.k4 + p.k5),
            })
        })
        .collect();
    let dek = deklar(&co.vat, &co.name, &period.nap, &co.submitter, &cells);
    let mut body = vat_line::pack_json(
        &period.iso,
        &period.nap,
        &co.name,
        &co.vat,
        &co.submitter,
        purchases,
        sales,
        &cells,
    );
    if let Some(map) = body.as_object_mut() {
        map.insert("vies".into(), serde_json::json!(vies_rows));
    }
    Ok(Pack {
        body,
        pok,
        pro,
        dek,
        vies,
        period_nap: period.nap.clone(),
    })
}

pub(crate) async fn pack(st: &AppState, headers: &HeaderMap, raw: &str) -> Result<Pack, ApiError> {
    let sub = auth_sub(st, headers)?;
    let company_id = active_or_one(st, &sub).await?;
    let period = match vat_fmt::parse_period(raw) {
        Ok(p) => p,
        Err(PeriodBad::Empty) => return Err(period_err(raw)),
        Err(PeriodBad::Format) => return Err(period_err(raw)),
    };
    collect(st, company_id, &period).await
}

pub async fn registers(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PeriodQ>,
) -> Result<Json<Value>, ApiError> {
    let packed = pack(&st, &headers, q.period.as_deref().unwrap_or("")).await?;
    Ok(Json(packed.body))
}

fn file_resp(data: Vec<u8>, mime: &'static str, filename: String) -> Response {
    let disp = format!("attachment; filename=\"{filename}\"");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_DISPOSITION, disp)
        .body(Body::from(data))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn export(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PeriodQ>,
) -> Result<Response, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let period = vat_fmt::parse_period(q.period.as_deref().unwrap_or("")).map_err(|_| period_err(q.period.as_deref().unwrap_or("")))?;
    crate::vat_margin::closing_guard(&st.db, company, &period.iso).await?;
    crate::oss_decl::closing_guard(&st.db, company, &period.iso).await?;
    crate::oss_return::closing_guard(&st.db, company, &period.iso).await?;
    let packed = pack(&st, &headers, q.period.as_deref().unwrap_or("")).await?;
    let kind = q.kind.unwrap_or_default();
    let resp = match kind.as_str() {
        "pokupki" => file_resp(packed.pok, "text/plain; charset=windows-1251", "POKUPKI.TXT".into()),
        "prodagbi" | "prodajbi" => {
            file_resp(packed.pro, "text/plain; charset=windows-1251", "PRODAGBI.TXT".into())
        }
        "vies" => file_resp(
            packed.vies,
            "text/plain; charset=windows-1251",
            format!("VIES_{}.TXT", packed.period_nap),
        ),
        "zip" => file_resp(
            vat_files::zip3(&packed.dek, &packed.pok, &packed.pro),
            "application/zip",
            format!("PPDDS_{}.zip", packed.period_nap),
        ),
        _ => file_resp(packed.dek, "text/plain; charset=windows-1251", "DEKLAR.TXT".into()),
    };
    Ok(resp)
}
