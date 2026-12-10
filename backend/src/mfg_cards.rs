//! Месечни производствени карти и общи производствени разходи.
//! Картата описва едно производство: сметка за производство (незавършено),
//! преки разходи по икономически елементи и продукти (рецепти или коефициенти).
//! Една сметка участва само в една активна карта; общите разходи са отделно.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Map, Value};

use crate::db::{cell_i32_at, cell_str, lit};
use crate::form::{self, active_or_one, auth_sub};
use crate::invoice_read;
use crate::{api_err, AppState, ApiError};

const SEL: &str = "SELECT id, company_id, name, kind, account_id, mat_account_id, services_account_id, depreciation_account_id, wages_account_id, insurance_account_id, taxes_account_id, other_account_id, is_active FROM mfg_cards";

pub const DIRECT_SLOTS: &[&str] = &[
    "mat_account_id",
    "services_account_id",
    "depreciation_account_id",
    "wages_account_id",
    "insurance_account_id",
    "taxes_account_id",
    "other_account_id",
];

async fn company(st: &AppState, headers: &HeaderMap) -> Result<i32, ApiError> {
    let sub = auth_sub(st, headers)?;
    let id = active_or_one(st, &sub).await?;
    if id <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "няма избрана активна фирма"));
    }
    Ok(id)
}

fn head(row: &crate::db::Row) -> Value {
    json!({
        "id": cell_i32_at(row, 0),
        "name": cell_str(row, 2),
        "kind": cell_str(row, 3),
        "account_id": cell_i32_at(row, 4),
        "mat_account_id": cell_i32_at(row, 5),
        "services_account_id": cell_i32_at(row, 6),
        "depreciation_account_id": cell_i32_at(row, 7),
        "wages_account_id": cell_i32_at(row, 8),
        "insurance_account_id": cell_i32_at(row, 9),
        "taxes_account_id": cell_i32_at(row, 10),
        "other_account_id": cell_i32_at(row, 11),
        "is_active": cell_i32_at(row, 12),
    })
}

pub(crate) async fn load_card(st: &AppState, id: i32, company: i32) -> Result<Value, ApiError> {
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE id = {id}")).await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "Картата не е намерена"));
    };
    if cell_i32_at(row, 1) != company {
        return Err(api_err(StatusCode::NOT_FOUND, "Картата не е намерена"));
    }
    let mut item = head(row);
    let prows = invoice_read::qry(
        &st.db,
        &format!("SELECT id, recipe_id, product_id, coefficient FROM mfg_card_products WHERE card_id = {id} ORDER BY id"),
    )
    .await?;
    item["products"] = json!(prows.iter().map(|r| json!({
        "id": cell_i32_at(r, 0),
        "recipe_id": cell_i32_at(r, 1),
        "product_id": cell_i32_at(r, 2),
        "coefficient": cell_str(r, 3),
    })).collect::<Vec<_>>());
    Ok(item)
}

pub async fn index(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE company_id = {company} ORDER BY id")).await?;
    let mut items = Vec::new();
    for row in &rows {
        items.push(load_card(&st, cell_i32_at(row, 0), company).await?);
    }
    Ok(Json(json!({ "items": items })))
}

pub async fn show(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    Ok(Json(load_card(&st, id, company).await?))
}

struct Fields {
    name: String,
    kind: String,
    accounts: Vec<(String, i32)>,
    active: i32,
}

fn fields_of(obj: &Map<String, Value>, cur: Option<&Value>) -> Result<Fields, ApiError> {
    let pick = |key: &str| -> Result<String, ApiError> {
        if let Some(v) = form::str_field(obj, key)? {
            return Ok(v);
        }
        Ok(cur.and_then(|c| c.get(key)).and_then(|v| v.as_str()).unwrap_or("").to_string())
    };
    let pick_i = |key: &str| -> Result<i32, ApiError> {
        if let Some(v) = form::i32_field(obj, key)? {
            return Ok(v);
        }
        Ok(cur.and_then(|c| c.get(key)).and_then(|v| v.as_i64()).unwrap_or(0) as i32)
    };
    let name = pick("name")?;
    if name.trim().is_empty() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "името е задължително"));
    }
    let kind = pick("kind")?;
    let kind = if kind.is_empty() { "recipes".to_string() } else { kind };
    if kind != "recipes" && kind != "actual" {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "видът е recipes или actual"));
    }
    let mut accounts = Vec::new();
    for slot in DIRECT_SLOTS.iter().chain(["account_id"].iter()) {
        accounts.push((slot.to_string(), pick_i(slot)?));
    }
    let active = match form::flag_field(obj, "is_active")? {
        Some(v) => v,
        None => cur.and_then(|c| c.get("is_active")).and_then(|v| v.as_i64()).unwrap_or(1) as i32,
    };
    Ok(Fields { name, kind, accounts, active })
}

/// Сметките на картата са свободни: никоя друга активна карта не ги ползва
/// (нито като преки, нито като сметка за производство).
async fn check_accounts(st: &AppState, company: i32, f: &Fields, self_id: i32) -> Result<(), ApiError> {
    let acc = |slot: &str| f.accounts.iter().find(|(s, _)| s == slot).map(|(_, v)| *v).unwrap_or(0);
    if acc("account_id") <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "сметката за производство е задължителна"));
    }
    if acc("mat_account_id") <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "сметката за разходи за материали е задължителна"));
    }
    for (slot, id) in &f.accounts {
        if *id > 0 {
            form::ensure_ref(&st.db, "accounts", *id, company, "сметката").await?;
        }
        let _ = slot;
    }
    if f.active != 1 {
        return Ok(());
    }
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE company_id = {company} AND is_active = 1 AND id != {self_id}")).await?;
    let mut mine: Vec<i32> = f.accounts.iter().map(|(_, v)| *v).filter(|v| *v > 0).collect();
    mine.sort();
    mine.dedup();
    if mine.len() != f.accounts.iter().filter(|(_, v)| *v > 0).count() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "една сметка не може да е на две места в картата"));
    }
    for row in &rows {
        let other = head(row);
        for slot in DIRECT_SLOTS.iter().chain(["account_id"].iter()) {
            let oid = other[slot].as_i64().unwrap_or(0) as i32;
            if oid > 0 && mine.contains(&oid) {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("сметката се ползва от активна карта „{}“", other["name"].as_str().unwrap_or(""))));
            }
        }
    }
    let oh = overhead_of(st, company).await?;
    for slot in DIRECT_SLOTS.iter().chain(["accumulate_account_id"].iter()) {
        let oid = oh[slot].as_i64().unwrap_or(0) as i32;
        if oid > 0 && mine.contains(&oid) {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "сметката е зададена като общ производствен разход"));
        }
    }
    Ok(())
}

async fn write_products(st: &AppState, card_id: i32, company: i32, kind: &str, obj: &Map<String, Value>) -> Result<(), ApiError> {
    let Some(arr) = obj.get("products").and_then(|v| v.as_array()) else {
        return Ok(());
    };
    invoice_read::exe(&st.db, &format!("DELETE FROM mfg_card_products WHERE card_id = {card_id}")).await?;
    let mut seen: Vec<i32> = Vec::new();
    for el in arr {
        let o = el.as_object().ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "продуктът трябва да е обект"))?;
        let (rid, pid, coef) = if kind == "recipes" {
            let rid = form::i32_field(o, "recipe_id")?.unwrap_or(0);
            if rid <= 0 {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "рецептата е задължителна"));
            }
            let recipe = crate::recipes::load_recipe(st, rid, company).await?;
            (rid, recipe.output_id, "1".to_string())
        } else {
            let pid = form::i32_field(o, "product_id")?.unwrap_or(0);
            if pid <= 0 {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "продуктът е задължителен"));
            }
            let coef = form::str_field(o, "coefficient")?.unwrap_or_else(|| "1".into());
            if crate::dec::or0(&coef) <= 0 {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "коефициентът трябва да е над 0"));
            }
            (0, pid, coef)
        };
        if seen.contains(&pid) {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "един и същ продукт не може да е на два реда"));
        }
        seen.push(pid);
        form::ensure_ref(&st.db, "products", pid, company, "продуктът").await?;
        let id = invoice_read::nid(&st.db, "mfg_card_products").await?;
        invoice_read::exe(
            &st.db,
            &format!(
                "INSERT INTO mfg_card_products (id, card_id, recipe_id, product_id, coefficient) VALUES ({id}, {card_id}, {rid}, {pid}, {})",
                lit(&coef)
            ),
        )
        .await?;
    }
    Ok(())
}

pub async fn create(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let company = company(&st, &headers).await?;
    let obj = form::object(&body)?;
    let f = fields_of(obj, None)?;
    check_accounts(&st, company, &f, 0).await?;
    let id = invoice_read::nid(&st.db, "mfg_cards").await?;
    insert(&st, id, company, &f).await?;
    write_products(&st, id, company, &f.kind, obj).await?;
    Ok((StatusCode::CREATED, Json(load_card(&st, id, company).await?)))
}

pub async fn update(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let cur = load_card(&st, id, company).await?;
    let obj = form::object(&body)?;
    let f = fields_of(obj, Some(&cur))?;
    check_accounts(&st, company, &f, id).await?;
    let sets: Vec<String> = f.accounts.iter().map(|(s, v)| format!("{s} = {v}")).collect();
    invoice_read::exe(
        &st.db,
        &format!(
            "UPDATE mfg_cards SET name = {}, kind = {}, is_active = {}, {} WHERE id = {id}",
            lit(&f.name), lit(&f.kind), f.active, sets.join(", ")
        ),
    )
    .await?;
    if obj.contains_key("products") {
        write_products(&st, id, company, &f.kind, obj).await?;
    }
    Ok(Json(load_card(&st, id, company).await?))
}

pub async fn delete(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<StatusCode, ApiError> {
    let company = company(&st, &headers).await?;
    let cur = load_card(&st, id, company).await?;
    let used = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM mfg_monthly WHERE company_id = {company} AND status = 'completed' AND data LIKE '%\"card_id\":{id}%'" ),
    )
    .await?;
    if !used.is_empty() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "картата участва в произведен месец и не се изтрива"));
    }
    let _ = cur;
    invoice_read::exe(&st.db, &format!("DELETE FROM mfg_card_products WHERE card_id = {id}")).await?;
    invoice_read::exe(&st.db, &format!("DELETE FROM mfg_cards WHERE id = {id}")).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn insert(st: &AppState, id: i32, company: i32, f: &Fields) -> Result<(), ApiError> {
    let acc = |slot: &str| f.accounts.iter().find(|(s, _)| s == slot).map(|(_, v)| *v).unwrap_or(0);
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO mfg_cards (id, company_id, name, kind, account_id, mat_account_id, services_account_id, depreciation_account_id, wages_account_id, insurance_account_id, taxes_account_id, other_account_id, is_active) \
             VALUES ({id}, {company}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
            lit(&f.name), lit(&f.kind), acc("account_id"), acc("mat_account_id"), acc("services_account_id"),
            acc("depreciation_account_id"), acc("wages_account_id"), acc("insurance_account_id"), acc("taxes_account_id"), acc("other_account_id"), f.active
        ),
    )
    .await
}

pub async fn overhead_of(st: &AppState, company: i32) -> Result<Value, ApiError> {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT id, accumulate_account_id, mat_account_id, services_account_id, depreciation_account_id, wages_account_id, insurance_account_id, taxes_account_id, other_account_id FROM mfg_overhead WHERE company_id = {company}"),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Ok(json!({
            "accumulate_account_id": 0, "mat_account_id": 0, "services_account_id": 0, "depreciation_account_id": 0,
            "wages_account_id": 0, "insurance_account_id": 0, "taxes_account_id": 0, "other_account_id": 0,
        }));
    };
    Ok(json!({
        "id": cell_i32_at(row, 0),
        "accumulate_account_id": cell_i32_at(row, 1),
        "mat_account_id": cell_i32_at(row, 2),
        "services_account_id": cell_i32_at(row, 3),
        "depreciation_account_id": cell_i32_at(row, 4),
        "wages_account_id": cell_i32_at(row, 5),
        "insurance_account_id": cell_i32_at(row, 6),
        "taxes_account_id": cell_i32_at(row, 7),
        "other_account_id": cell_i32_at(row, 8),
    }))
}

pub async fn overhead_show(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    Ok(Json(overhead_of(&st, company).await?))
}

pub async fn overhead_put(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let obj = form::object(&body)?;
    let mut vals: Vec<(String, i32)> = Vec::new();
    for slot in DIRECT_SLOTS.iter().chain(["accumulate_account_id"].iter()) {
        let v = form::i32_field(obj, slot)?.unwrap_or(0);
        if v > 0 {
            form::ensure_ref(&st.db, "accounts", v, company, "сметката").await?;
        }
        vals.push((slot.to_string(), v));
    }
    let get = |slot: &str| vals.iter().find(|(s, _)| s == slot).map(|(_, v)| *v).unwrap_or(0);
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE company_id = {company} AND is_active = 1")).await?;
    for row in &rows {
        let other = head(row);
        for (slot, v) in &vals {
            if *v <= 0 {
                continue;
            }
            for dslot in DIRECT_SLOTS.iter().chain(["account_id"].iter()) {
                if other[dslot].as_i64() == Some(*v as i64) {
                    let _ = slot;
                    return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("сметката е пряк разход на активна карта „{}“", other["name"].as_str().unwrap_or(""))));
                }
            }
        }
    }
    let cur = overhead_of(&st, company).await?;
    if cur.get("id").and_then(|v| v.as_i64()).unwrap_or(0) > 0 {
        let sets: Vec<String> = vals.iter().map(|(s, v)| format!("{s} = {v}")).collect();
        invoice_read::exe(&st.db, &format!("UPDATE mfg_overhead SET {} WHERE company_id = {company}", sets.join(", "))).await?;
    } else {
        let id = invoice_read::nid(&st.db, "mfg_overhead").await?;
        invoice_read::exe(
            &st.db,
            &format!(
                "INSERT INTO mfg_overhead (id, company_id, accumulate_account_id, mat_account_id, services_account_id, depreciation_account_id, wages_account_id, insurance_account_id, taxes_account_id, other_account_id) \
                 VALUES ({id}, {company}, {}, {}, {}, {}, {}, {}, {}, {})",
                get("accumulate_account_id"), get("mat_account_id"), get("services_account_id"), get("depreciation_account_id"),
                get("wages_account_id"), get("insurance_account_id"), get("taxes_account_id"), get("other_account_id")
            ),
        )
        .await?;
    }
    Ok(Json(overhead_of(&st, company).await?))
}

/// Рецепта в активна карта не се деактивира и не се трие.
pub async fn recipe_in_active_card(st: &AppState, company: i32, recipe_id: i32) -> Result<bool, ApiError> {
    let rows = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT c.id FROM mfg_card_products p, mfg_cards c WHERE p.card_id = c.id AND c.company_id = {company} AND c.is_active = 1 AND p.recipe_id = {recipe_id}"
        ),
    )
    .await?;
    Ok(!rows.is_empty())
}