//! Месечно производство (стъпка 6 от приключването): един запис за месеца
//! върху участващите карти. „Сметката на месеца“: материали + преки + общи
//! + начално незавършено − крайно незавършено = себестойност на продукцията.
//! Черновата пази входните данни като JSON; прегледът смята без запис.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Value};

use crate::db::{cell_i32_at, cell_str, lit, Db};
use crate::dec;
use crate::form::{self, active_or_one, auth_sub};
use crate::invoice_read;
use crate::mfg_cards;
use crate::periods;
use crate::posting::{self, Side};
use crate::stock_replay;
use crate::stock_rules;
use crate::{api_err, AppState, ApiError};

pub const TYPE: &str = "mfg_monthly";

async fn company(st: &AppState, headers: &HeaderMap) -> Result<i32, ApiError> {
    let sub = auth_sub(st, headers)?;
    let id = active_or_one(st, &sub).await?;
    if id <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "няма избрана активна фирма"));
    }
    Ok(id)
}

fn month_bounds(month: &str) -> Result<(String, String), ApiError> {
    let b = month.as_bytes();
    if month.len() != 7
        || b[4] != b'-'
        || !b[..4].iter().all(|c| c.is_ascii_digit())
        || !b[5..].iter().all(|c| c.is_ascii_digit())
    {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "месецът е във формат ГГГГ-ММ"));
    }
    let y: i32 = month[..4].parse().map_err(|_| api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалиден месец"))?;
    let m: u32 = month[5..7].parse().map_err(|_| api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалиден месец"))?;
    if !(1..=12).contains(&m) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалиден месец"));
    }
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let next = chrono::NaiveDate::from_ymd_opt(ny, nm, 1).ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалиден месец"))?;
    let last = next - chrono::Duration::days(1);
    Ok((format!("{y}-{m:02}-01"), last.format("%Y-%m-%d").to_string()))
}

/// Салдо по префикс на сметка (с подсметките) в диапазон: дебит минус кредит.
pub(crate) async fn prefix_balance_pub(db: &Db, company: i32, prefix: &str, from: &str, to: &str) -> Result<i128, ApiError> {
    prefix_balance(db, company, prefix, from, to).await
}

async fn prefix_balance(db: &Db, company: i32, prefix: &str, from: &str, to: &str) -> Result<i128, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT l.account_number, l.direction, l.amount FROM journal_lines l, journal_entries e \
             WHERE l.entry_id = e.id AND e.company_id = {company} AND e.entry_date >= {} AND e.entry_date <= {}",
            lit(from), lit(to)
        ),
    )
    .await?;
    let mut sum = 0i128;
    for r in &rows {
        if !cell_str(r, 0).starts_with(prefix) {
            continue;
        }
        let v = dec::or0(&cell_str(r, 2));
        sum = if cell_str(r, 1) == "debit" { dec::add(sum, v).unwrap_or(sum) } else { dec::sub(sum, v).unwrap_or(sum) };
    }
    Ok(sum)
}

async fn account_prefix(db: &Db, company: i32, id: i32) -> Result<String, ApiError> {
    Ok(posting::by_id(db, company, id).await?.number)
}

struct ProdCalc {
    product_id: i32,
    order_id: i32,
    quantity: String,
    materials: i128,
    total: i128,
}

struct CardCalc {
    card: Value,
    materials: i128,
    direct: i128,
    overhead_share: i128,
    wip_begin: i128,
    wip_end: i128,
    to_products: i128,
    share: String,
    prods: Vec<ProdCalc>,
    mat_sides: Vec<(i32, i32, i128)>,
    monthly_mat_total: i128,
}

fn data_cards(data: &Value) -> Vec<Value> {
    data.get("cards").and_then(|v| v.as_array()).cloned().unwrap_or_default()
}

fn dstr(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn dnum(v: &Value, key: &str) -> i128 {
    dec::or0(&dstr(v, key))
}

/// Автоматична чернова: активните карти с продуктите им и закачените
/// производства по рецепти от месеца.
pub async fn draft(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let company = company(&st, &headers).await?;
    let obj = form::object(&body)?;
    let month = form::required(form::str_field(obj, "month")?, "month")?;
    let (first, last) = month_bounds(&month)?;
    let existing = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM mfg_monthly WHERE company_id = {company} AND month = {}", lit(&month)),
    )
    .await?;
    if !existing.is_empty() {
        return Err(api_err(StatusCode::CONFLICT, "вече има запис за този месец"));
    }
    let cards = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM mfg_cards WHERE company_id = {company} AND is_active = 1 ORDER BY id"),
    )
    .await?;
    let orders = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT id, recipe_id FROM production_orders WHERE company_id = {company} AND status = 'completed' AND kind = 'production' AND order_date >= {} AND order_date <= {}",
            lit(&first), lit(&last)
        ),
    )
    .await?;
    let mut dcards = Vec::new();
    for c in &cards {
        let cid = cell_i32_at(c, 0);
        let card = mfg_cards::show(State(st.clone()), headers.clone(), Path(cid)).await?.0;
        let recipe_ids: Vec<i64> = card["products"].as_array().unwrap_or(&Vec::new()).iter().map(|p| p["recipe_id"].as_i64().unwrap_or(0)).collect();
        let mut dorders = Vec::new();
        for o in &orders {
            if recipe_ids.contains(&cell_i32_at(o, 1).into()) {
                dorders.push(json!({"order_id": cell_i32_at(o, 0), "participates": 1}));
            }
        }
        let dprods: Vec<Value> = card["products"]
            .as_array()
            .unwrap_or(&Vec::new())
            .iter()
            .map(|p| {
                json!({
                    "product_id": p["product_id"],
                    "recipe_id": p["recipe_id"],
                    "quantity": "0",
                    "coefficient": p["coefficient"],
                    "added": 0,
                    "share_amount": "",
                })
            })
            .collect();
        dcards.push(json!({
            "card_id": cid,
            "participates": 1,
            "wip_percent": "",
            "wip_amount": "",
            "share_percent": "",
            "products": dprods,
            "orders": dorders,
        }));
    }
    let data = json!({ "cards": dcards });
    let id = invoice_read::nid(&st.db, "mfg_monthly").await?;
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO mfg_monthly (id, company_id, month, status, data, journal_entry_id, total_cost) \
             VALUES ({id}, {company}, {}, 'draft', {}, 0, '0.00')",
            lit(&month), lit(&data.to_string())
        ),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(load(&st, id, company).await?)))
}

async fn load(st: &AppState, id: i32, company: i32) -> Result<Value, ApiError> {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT id, month, status, data, journal_entry_id, total_cost FROM mfg_monthly WHERE id = {id} AND company_id = {company}"),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "Месечното производство не е намерено"));
    };
    let data: Value = serde_json::from_str(&cell_str(row, 3)).unwrap_or(json!({}));
    Ok(json!({
        "id": cell_i32_at(row, 0),
        "month": cell_str(row, 1),
        "status": cell_str(row, 2),
        "data": data,
        "journal_entry_id": cell_i32_at(row, 4),
        "total_cost": cell_str(row, 5),
    }))
}

pub async fn show(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    Ok(Json(load(&st, id, company).await?))
}

pub async fn index(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM mfg_monthly WHERE company_id = {company} ORDER BY month DESC, id DESC"),
    )
    .await?;
    let mut items = Vec::new();
    for r in &rows {
        items.push(load(&st, cell_i32_at(r, 0), company).await?);
    }
    Ok(Json(json!({ "items": items })))
}

pub async fn update(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let cur = load(&st, id, company).await?;
    if cur["status"].as_str() != Some("draft") {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "произведен месец не се редактира — изтрийте документа"));
    }
    let obj = form::object(&body)?;
    if let Some(data) = obj.get("data") {
        invoice_read::exe(
            &st.db,
            &format!("UPDATE mfg_monthly SET data = {} WHERE id = {id}", lit(&data.to_string())),
        )
        .await?;
    }
    Ok(Json(load(&st, id, company).await?))
}

pub async fn delete(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<StatusCode, ApiError> {
    let company = company(&st, &headers).await?;
    let cur = load(&st, id, company).await?;
    if !matches!(cur["status"].as_str(), Some("draft") | Some("skipped")) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "произведен месец се връща чрез изтриване на документа"));
    }
    invoice_read::exe(&st.db, &format!("DELETE FROM mfg_monthly WHERE id = {id}")).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// „Без производство за мм.гггг“ — стъпка 6 се отчита изпълнена без пускане.
pub async fn skip(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let company = company(&st, &headers).await?;
    let obj = form::object(&body)?;
    let month = form::required(form::str_field(obj, "month")?, "month")?;
    month_bounds(&month)?;
    let existing = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM mfg_monthly WHERE company_id = {company} AND month = {}", lit(&month)),
    )
    .await?;
    if !existing.is_empty() {
        return Err(api_err(StatusCode::CONFLICT, "вече има запис за този месец"));
    }
    let id = invoice_read::nid(&st.db, "mfg_monthly").await?;
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO mfg_monthly (id, company_id, month, status, data, journal_entry_id, total_cost) \
             VALUES ({id}, {company}, {}, 'skipped', '{{\"cards\":[]}}', 0, '0.00')",
            lit(&month)
        ),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(load(&st, id, company).await?)))
}

/// Дали стъпка 6 е изпълнена за месеца (произведен или маркиран без производство).
pub(crate) async fn month_done(db: &Db, company: i32, month: &str) -> Result<bool, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT id FROM mfg_monthly WHERE company_id = {company} AND month = {} AND status IN ('completed', 'skipped')",
            lit(month)
        ),
    )
    .await?;
    Ok(!rows.is_empty())
}

/// Изтриване на документа: разосчетоводява и връща черновата.
pub async fn unpost(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let cur = load(&st, id, company).await?;
    if cur["status"].as_str() != Some("completed") {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "месецът не е произведен"));
    }
    let month = cur["month"].as_str().unwrap_or("");
    periods::assert_open(&st.db, company, month).await?;
    let (first, last) = month_bounds(month)?;
    for dtype in ["stock_writeoff", "closing"] {
        let done = invoice_read::qry(
            &st.db,
            &format!(
                "SELECT id FROM journal_entries WHERE company_id = {company} AND document_type = {} AND entry_date >= {} AND entry_date <= {}",
                lit(dtype), lit(&first), lit(&last)
            ),
        )
        .await?;
        if !done.is_empty() {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "за месеца вече има изписани запаси или приключени разходи — първо изтрийте документа им"));
        }
    }
    crate::stock_journal::wipe_doc(&st.db, company, TYPE, id).await?;
    invoice_read::exe(
        &st.db,
        &format!("UPDATE mfg_monthly SET status = 'draft', journal_entry_id = 0, total_cost = '0.00' WHERE id = {id}"),
    )
    .await?;
    Ok(Json(load(&st, id, company).await?))
}

async fn compute(st: &AppState, company: i32, month: &str, data: &Value) -> Result<(Vec<CardCalc>, i128, Vec<Side>, Value), ApiError> {
    let (first, last) = month_bounds(month)?;
    let (states, method) = stock_replay::states_before_production(&st.db, company, &last, i32::MAX).await?;
    let rules = stock_rules::load(&st.db, company).await?;
    let oh = mfg_cards::overhead_of(st, company).await?;
    let mut oh_accounts: Vec<(i32, i128)> = Vec::new();
    let mut overhead_total = 0i128;
    for slot in mfg_cards::DIRECT_SLOTS {
        let id = oh[slot].as_i64().unwrap_or(0) as i32;
        if id <= 0 {
            continue;
        }
        let prefix = account_prefix(&st.db, company, id).await?;
        let bal = prefix_balance(&st.db, company, &prefix, &first, &last).await?;
        if bal < 0 {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("общ разход {prefix} е с кредитно салдо за месеца")));
        }
        overhead_total = dec::add(overhead_total, bal).unwrap_or(overhead_total);
        oh_accounts.push((id, bal));
    }
    let dcards = data_cards(data);
    let mut calcs: Vec<CardCalc> = Vec::new();
    for dc in &dcards {
        if dc.get("participates").and_then(|v| v.as_i64()).unwrap_or(1) == 0 {
            continue;
        }
        let cid = dc.get("card_id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let card = match mfg_cards::load_card(st, cid, company).await {
            Ok(c) if c["is_active"].as_i64() == Some(1) => c,
            _ => continue,
        };
        let kind = card["kind"].as_str().unwrap_or("recipes").to_string();
        let mut materials = 0i128;
        let mut direct = 0i128;
        let mut mat_sides: Vec<(i32, i32, i128)> = Vec::new();
        let mut monthly_mat_total = 0i128;
        let mut prods: Vec<ProdCalc> = Vec::new();
        let mat_id = card["mat_account_id"].as_i64().unwrap_or(0) as i32;
        if kind == "recipes" {
            for p in dc["products"].as_array().unwrap_or(&Vec::new()) {
                let q = dnum(p, "quantity");
                let pid = p.get("product_id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let rid = p.get("recipe_id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                if q <= 0 || rid <= 0 {
                    continue;
                }
                let recipe = crate::recipes::load_recipe(st, rid, company).await?;
                let mut pm = 0i128;
                for line in &recipe.lines {
                    let need = dec::or0(&crate::mfg::scale_pub(&line.quantity, &dec::qty(q), &recipe.output_qty, &line.wastage));
                    if need <= 0 {
                        continue;
                    }
                    let mut stt = states.get(&line.product_id).cloned().unwrap_or_default();
                    let (cost, miss) = stock_replay::issue(&mut stt, need, 0, &method);
                    if miss > 0 {
                        let name = crate::mfg::product_name_pub(st, line.product_id, company).await.unwrap_or_default();
                        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("недостиг на {name}: липсват {}", dec::qty(miss))));
                    }
                    pm = dec::add(pm, cost).unwrap_or(pm);
                    if cost > 0 {
                        mat_sides.push((line.product_id, mat_id, cost));
                    }
                }
                monthly_mat_total = dec::add(monthly_mat_total, pm).unwrap_or(monthly_mat_total);
                materials = dec::add(materials, pm).unwrap_or(materials);
                prods.push(ProdCalc { product_id: pid, order_id: 0, quantity: dec::qty(q), materials: pm, total: 0 });
            }
            let linked = dc["orders"].as_array().cloned().unwrap_or_default();
            for o in linked {
                if o.get("participates").and_then(|v| v.as_i64()).unwrap_or(1) == 0 {
                    continue;
                }
                let oid = o.get("order_id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let orows = invoice_read::qry(
                    &st.db,
                    &format!("SELECT output_product_id, quantity, material_cost FROM production_orders WHERE id = {oid} AND company_id = {company} AND status = 'completed'"),
                )
                .await?;
                let Some(orow) = orows.first() else { continue };
                let cost = dec::or0(&cell_str(orow, 2));
                materials = dec::add(materials, cost).unwrap_or(materials);
                prods.push(ProdCalc {
                    product_id: cell_i32_at(orow, 0),
                    order_id: oid,
                    quantity: cell_str(orow, 1),
                    materials: cost,
                    total: 0,
                });
            }
            for slot in mfg_cards::DIRECT_SLOTS.iter().skip(1) {
                let id = card[slot].as_i64().unwrap_or(0) as i32;
                if id <= 0 {
                    continue;
                }
                let prefix = account_prefix(&st.db, company, id).await?;
                let bal = prefix_balance(&st.db, company, &prefix, &first, &last).await?;
                if bal < 0 {
                    return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("разход {prefix} е с кредитно салдо за месеца")));
                }
                direct = dec::add(direct, bal).unwrap_or(direct);
            }
        } else {
            let prefix = account_prefix(&st.db, company, mat_id).await?;
            materials = prefix_balance(&st.db, company, &prefix, &first, &last).await?;
            if materials < 0 {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("материалите {prefix} са с кредитно салдо за месеца")));
            }
            for slot in mfg_cards::DIRECT_SLOTS.iter().skip(1) {
                let id = card[slot].as_i64().unwrap_or(0) as i32;
                if id <= 0 {
                    continue;
                }
                let pfx = account_prefix(&st.db, company, id).await?;
                let bal = prefix_balance(&st.db, company, &pfx, &first, &last).await?;
                if bal < 0 {
                    return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("разход {pfx} е с кредитно салдо за месеца")));
                }
                direct = dec::add(direct, bal).unwrap_or(direct);
            }
            for p in dc["products"].as_array().unwrap_or(&Vec::new()) {
                let q = dnum(p, "quantity");
                if q <= 0 {
                    continue;
                }
                prods.push(ProdCalc {
                    product_id: p.get("product_id").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    order_id: 0,
                    quantity: dec::qty(q),
                    materials: 0,
                    total: 0,
                });
            }
        }
        let acc_id = card["account_id"].as_i64().unwrap_or(0) as i32;
        let acc_prefix = account_prefix(&st.db, company, acc_id).await?;
        let wip_begin = prefix_balance(&st.db, company, &acc_prefix, "0000-01-01", &last).await?;
        if wip_begin < 0 {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("сметка {acc_prefix} е с кредитно салдо (незавършено производство)")));
        }
        calcs.push(CardCalc {
            card,
            materials,
            direct,
            overhead_share: 0,
            wip_begin,
            wip_end: 0,
            to_products: 0,
            share: dstr(dc, "share_percent"),
            prods,
            mat_sides,
            monthly_mat_total,
        });
    }
    // Дялове на общите разходи: ръчни проценти (сбор 100) или по база материали+преки.
    let manual: Vec<i128> = calcs.iter().map(|c| dec::or0(&c.share)).collect();
    let use_manual = manual.iter().any(|v| *v > 0);
    let bases: Vec<i128> = calcs.iter().map(|c| dec::add(c.materials, c.direct).unwrap_or(0)).collect();
    let base_sum: i128 = bases.iter().sum();
    if use_manual {
        let sum: i128 = manual.iter().sum();
        if dec::text(sum, 2) != "100.00" {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "ръчните проценти трябва да са със сбор 100"));
        }
    }
    for (i, c) in calcs.iter_mut().enumerate() {
        let pct = if use_manual {
            manual[i]
        } else if base_sum > 0 {
            dec::div(dec::mul(bases[i], dec::or0("100")).unwrap_or(0), base_sum).unwrap_or(0)
        } else {
            dec::or0("0")
        };
        c.overhead_share = dec::div(dec::mul(overhead_total, pct).unwrap_or(0), dec::or0("100")).unwrap_or(0);
        let dc = &dcards[i];
        let base_wip = dec::add(dec::add(dec::add(c.wip_begin, c.direct).unwrap_or(0), c.overhead_share).unwrap_or(0), if c.card["kind"].as_str() == Some("actual") { c.materials } else { 0 }).unwrap_or(0);
        let amt = dstr(dc, "wip_amount");
        let pctw = dstr(dc, "wip_percent");
        c.wip_end = if !amt.trim().is_empty() {
            dec::or0(&amt)
        } else if !pctw.trim().is_empty() {
            dec::div(dec::mul(base_wip, dec::or0(&pctw)).unwrap_or(0), dec::or0("100")).unwrap_or(0)
        } else {
            0
        };
        if c.wip_end < 0 || c.wip_end > base_wip {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "крайното незавършено производство е извън базата"));
        }
        // Прикачените производства вече са заприходени от поръчките си —
        // месечният документ добавя само месечните материали и разходите.
        let own_mat = if c.card["kind"].as_str() == Some("recipes") { c.monthly_mat_total } else { c.materials };
        c.to_products = dec::sub(dec::add(dec::add(dec::add(own_mat, c.direct).unwrap_or(0), c.overhead_share).unwrap_or(0), c.wip_begin).unwrap_or(0), c.wip_end).unwrap_or(0);
    }
    // Разпределение между продуктите и статиите.
    let mut sides: Vec<Side> = Vec::new();
    let mut total = 0i128;
    let mut cards_json = Vec::new();
    let accumulate = oh["accumulate_account_id"].as_i64().unwrap_or(0) as i32;
    if overhead_total > 0 && accumulate > 0 {
        let acc = posting::by_id(&st.db, company, accumulate).await?;
        for (id, bal) in &oh_accounts {
            if *bal == 0 {
                continue;
            }
            let a = posting::by_id(&st.db, company, *id).await?;
            sides.push(Side { account: acc.clone(), direction: "debit", amount: dec::money(*bal) });
            sides.push(Side { account: a, direction: "credit", amount: dec::money(*bal) });
        }
    }
    for (i, c) in calcs.iter_mut().enumerate() {
        let acc_id = c.card["account_id"].as_i64().unwrap_or(0) as i32;
        let acc = posting::by_id(&st.db, company, acc_id).await?;
        let mat_id = c.card["mat_account_id"].as_i64().unwrap_or(0) as i32;
        let mat_acc = posting::by_id(&st.db, company, mat_id).await?;
        let kind = c.card["kind"].as_str().unwrap_or("recipes");
        if kind == "recipes" {
            for (pid, _m, cost) in &c.mat_sides {
                let meta = stock_rules::named(&st.db, *pid, company).await?;
                let inv = posting::by_id(&st.db, company, meta.inventory).await?;
                sides.push(Side { account: mat_acc.clone(), direction: "debit", amount: dec::money(*cost) });
                sides.push(Side { account: inv, direction: "credit", amount: dec::money(*cost) });
            }
            if c.monthly_mat_total > 0 {
                sides.push(Side { account: acc.clone(), direction: "debit", amount: dec::money(c.monthly_mat_total) });
                sides.push(Side { account: mat_acc.clone(), direction: "credit", amount: dec::money(c.monthly_mat_total) });
            }
        } else if c.materials > 0 {
            sides.push(Side { account: acc.clone(), direction: "debit", amount: dec::money(c.materials) });
            sides.push(Side { account: mat_acc.clone(), direction: "credit", amount: dec::money(c.materials) });
        }
        for slot in mfg_cards::DIRECT_SLOTS.iter().skip(1) {
            let id = c.card[slot].as_i64().unwrap_or(0) as i32;
            if id <= 0 {
                continue;
            }
            let prefix = account_prefix(&st.db, company, id).await?;
            let bal = prefix_balance(&st.db, company, &prefix, &month_bounds(month)?.0, &month_bounds(month)?.1).await?;
            if bal == 0 {
                continue;
            }
            let a = posting::by_id(&st.db, company, id).await?;
            sides.push(Side { account: acc.clone(), direction: "debit", amount: dec::money(bal) });
            sides.push(Side { account: a, direction: "credit", amount: dec::money(bal) });
        }
        if c.overhead_share > 0 {
            if accumulate > 0 {
                let oacc = posting::by_id(&st.db, company, accumulate).await?;
                sides.push(Side { account: acc.clone(), direction: "debit", amount: dec::money(c.overhead_share) });
                sides.push(Side { account: oacc, direction: "credit", amount: dec::money(c.overhead_share) });
            } else {
                let pct = dec::div(dec::mul(c.overhead_share, dec::or0("100")).unwrap_or(0), overhead_total.max(1)).unwrap_or(0);
                for (id, bal) in &oh_accounts {
                    let part = dec::div(dec::mul(*bal, pct).unwrap_or(0), dec::or0("100")).unwrap_or(0);
                    if part == 0 {
                        continue;
                    }
                    let a = posting::by_id(&st.db, company, *id).await?;
                    sides.push(Side { account: acc.clone(), direction: "debit", amount: dec::money(part) });
                    sides.push(Side { account: a, direction: "credit", amount: dec::money(part) });
                }
            }
        }
        // ключ за разпределяне: материали (рецепти) или количество × коефициент
        let dc = &dcards[i];
        let manual_amounts: Vec<i128> = dc["products"].as_array().unwrap_or(&Vec::new()).iter().map(|p| dec::or0(&dstr(p, "share_amount"))).collect();
        let use_manual_amt = kind == "actual" && manual_amounts.iter().any(|v| *v > 0);
        let own_mat = if kind == "recipes" { c.monthly_mat_total } else { 0 };
        let extra_pool = dec::sub(c.to_products, own_mat).unwrap_or(0);
        let mut keys: Vec<i128> = if kind == "recipes" {
            c.prods.iter().map(|p| p.materials).collect()
        } else {
            c.prods
                .iter()
                .enumerate()
                .map(|(j, p)| {
                    let coef = dc["products"].as_array().unwrap_or(&Vec::new()).get(j).map(|x| dec::or0(&dstr(x, "coefficient"))).unwrap_or(dec::or0("1"));
                    dec::mul(dec::or0(&p.quantity), coef).unwrap_or(0)
                })
                .collect()
        };
        if keys.iter().all(|k| *k == 0) {
            keys = c.prods.iter().map(|p| dec::or0(&p.quantity)).collect();
        }
        let key_sum: i128 = keys.iter().sum();
        let mut assigned = 0i128;
        let n = c.prods.len();
        for (j, p) in c.prods.iter_mut().enumerate() {
            let share = if use_manual_amt {
                manual_amounts.get(j).copied().unwrap_or(0)
            } else if j + 1 == n {
                dec::sub(extra_pool, assigned).unwrap_or(0)
            } else if key_sum > 0 {
                dec::div(dec::mul(extra_pool, keys[j]).unwrap_or(0), key_sum).unwrap_or(0)
            } else {
                0
            };
            p.total = if p.order_id > 0 { share } else { dec::add(p.materials, share).unwrap_or(share) };
            assigned = dec::add(assigned, share).unwrap_or(assigned);
            if p.total > 0 {
                let meta = stock_rules::named(&st.db, p.product_id, company).await?;
                let inv = posting::by_id(&st.db, company, meta.inventory).await?;
                sides.push(Side { account: inv, direction: "debit", amount: dec::money(p.total) });
                sides.push(Side { account: acc.clone(), direction: "credit", amount: dec::money(p.total) });
                total = dec::add(total, p.total).unwrap_or(total);
            }
        }
        if use_manual_amt && assigned != c.to_products {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "ръчните суми трябва да са точно сумата за разпределяне"));
        }
        cards_json.push(json!({
            "card_id": c.card["id"],
            "name": c.card["name"],
            "kind": kind,
            "materials": dec::money(c.materials),
            "direct": dec::money(c.direct),
            "overhead_share": dec::money(c.overhead_share),
            "wip_begin": dec::money(c.wip_begin),
            "wip_end": dec::money(c.wip_end),
            "to_products": dec::money(c.to_products),
            "products": c.prods.iter().map(|p| json!({
                "product_id": p.product_id,
                "order_id": p.order_id,
                "quantity": p.quantity,
                "materials": dec::money(p.materials),
                "total": dec::money(p.total),
                "unit_cost": if dec::or0(&p.quantity) > 0 { dec::text(dec::div(p.total, dec::or0(&p.quantity)).unwrap_or(0), 6) } else { "0.000000".into() },
            })).collect::<Vec<_>>(),
        }));
    }
    let entries: Vec<Value> = sides
        .iter()
        .map(|s| {
            json!({
                "debit_number": if s.direction == "debit" { s.account.number.clone() } else { String::new() },
                "credit_number": if s.direction == "credit" { s.account.number.clone() } else { String::new() },
                "account_number": s.account.number,
                "account_name": s.account.name,
                "direction": s.direction,
                "amount": s.amount,
            })
        })
        .collect();
    Ok((calcs, total, sides, json!({ "cards": cards_json, "overhead_total": dec::money(overhead_total), "entries": entries, "total_cost": dec::money(total) })))
}

pub async fn preview(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let cur = load(&st, id, company).await?;
    let month = cur["month"].as_str().unwrap_or("").to_string();
    let (_, _, _, summary) = compute(&st, company, &month, &cur["data"]).await?;
    Ok(Json(summary))
}

pub async fn run(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let cur = load(&st, id, company).await?;
    if cur["status"].as_str() == Some("completed") {
        return Err(api_err(StatusCode::CONFLICT, "месецът е вече произведен"));
    }
    let month = cur["month"].as_str().unwrap_or("").to_string();
    periods::assert_open(&st.db, company, &month).await?;
    let (first, last) = month_bounds(&month)?;
    for dtype in ["stock_writeoff", "closing"] {
        let done = invoice_read::qry(
            &st.db,
            &format!(
                "SELECT id FROM journal_entries WHERE company_id = {company} AND document_type = {} AND entry_date >= {} AND entry_date <= {}",
                lit(dtype), lit(&first), lit(&last)
            ),
        )
        .await?;
        if !done.is_empty() {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "за месеца вече има изписани запаси или приключени разходи — производството е преди тях"));
        }
    }
    let (_, total, sides, _) = compute(&st, company, &month, &cur["data"]).await?;
    let number = format!("МЕСПР-{month}");
    let entry = if sides.is_empty() {
        0
    } else {
        crate::stock_journal::write_chunked(&st.db, company, TYPE, id, &number, &last, &format!("Месечно производство {month}"), &sides).await?
    };
    invoice_read::exe(
        &st.db,
        &format!(
            "UPDATE mfg_monthly SET status = 'completed', journal_entry_id = {entry}, total_cost = {} WHERE id = {id}",
            lit(&dec::money(total))
        ),
    )
    .await?;
    Ok(Json(load(&st, id, company).await?))
}