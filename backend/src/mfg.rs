//! Поръчки за производство. Потвърждението маркира поръчката.
//! Себестойността и записът в дневника идват от преизчислението по правилата.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Value};

use crate::db::{cell_i32_at, cell_str, lit};
use crate::dec::{self, qty};
use crate::form::{self, active_or_one, auth_sub};
use crate::invoice_read;
use crate::pagination::{paginate, PageQuery};
use crate::periods;
use crate::posting;

use crate::recipes;
use crate::stock_replay;
use crate::stock_rules;
use crate::{api_err, AppState, ApiError};

const SEL: &str = "SELECT id, number, recipe_id, output_product_id, quantity, location_id, order_date, status, notes, material_cost, journal_entry_id, company_id, kind FROM production_orders";

pub async fn index(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let stamps = crate::audit::stamps_for(&st.db, company, "production_order").await?;
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE company_id = {company} ORDER BY id")).await?;
    let mut items: Vec<Value> = Vec::new();
    for row in &rows {
        let mut item = one(&st, row, false).await?;
        let id = cell_i32_at(row, 0);
        crate::audit::attach_stamp(&mut item, stamps.get(&id));
        items.push(item);
    }
    Ok(paginate(items, &q))
}

pub async fn show(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    Ok(Json(load_with_audit(&st, id, company).await?))
}

async fn load_with_audit(st: &AppState, id: i32, company: i32) -> Result<Value, ApiError> {
    let mut v = load(st, id, company).await?;
    let stamps = crate::audit::stamps_for(&st.db, company, "production_order").await?;
    crate::audit::attach_stamp(&mut v, stamps.get(&id));
    v["audit_history"] = json!(crate::audit::history_for(&st.db, company, "production_order", id).await?);
    Ok(v)
}

pub async fn create(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let sub = auth_sub(&st, &headers)?;
    let company = company(&st, &headers).await?;
    let obj = form::object(&body)?;
    let recipe_id = form::i32_field(obj, "recipe_id")?.unwrap_or(0);
    if recipe_id <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "рецептата е задължителна"));
    }
    let recipe = recipes::load_recipe(&st, recipe_id, company).await?;
    let act = invoice_read::qry(
        &st.db,
        &format!("SELECT is_active FROM recipes WHERE id = {recipe_id} AND company_id = {company}"),
    )
    .await?;
    if act.first().map(|r| cell_i32_at(r, 0)).unwrap_or(0) != 1 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "рецептата не е активна"));
    }
    let quantity = qty_of(&form::required(form::str_field(obj, "quantity")?, "quantity")?)?;
    if dec::or0(&quantity) <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "количеството трябва да е по-голямо от 0"));
    }
    let location_id = form::i32_field(obj, "location_id")?.unwrap_or(0);
    form::ensure_ref(&st.db, "company_locations", location_id, company, "обектът").await?;
    form::ensure_ref(&st.db, "products", recipe.output_id, company, "артикулът").await?;
    for line in &recipe.lines {
        form::ensure_ref(&st.db, "products", line.product_id, company, "артикулът").await?;
    }
    let order_date = form::str_field(obj, "order_date")?.unwrap_or_default();
    let notes = form::str_field(obj, "notes")?.unwrap_or_default();
    let id = invoice_read::nid(&st.db, "production_orders").await?;
    let number = format!("ПР-{id}");
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO production_orders (id, company_id, number, recipe_id, output_product_id, quantity, location_id, order_date, status, notes, material_cost, journal_entry_id, kind) \
             VALUES ({id}, {company}, {}, {recipe_id}, {}, {}, {location_id}, {}, 'draft', {}, '0.00', 0, {})",
            lit(&number), recipe.output_id, lit(&quantity), lit(&order_date), lit(&notes), lit(&recipe.kind)
        ),
    )
    .await?;
    if let Err(e) = copy_lines(&st, id, company, &recipe, &quantity).await {
        let _ = wipe(&st, id).await;
        return Err(e);
    }
    let after = load(&st, id, company).await?;
    let summary = format!("Създадена поръчка за производство {number} ({order_date}), к-во {quantity}");
    crate::audit::record(
        &st.db,
        company,
        &sub,
        "production_order",
        id,
        &number,
        "create",
        &summary,
        "",
        "0.00",
        None,
        Some(&after),
    )
    .await;
    Ok((StatusCode::CREATED, Json(load_with_audit(&st, id, company).await?)))
}

/// Редакция на чернова: полета и корекции на фактически вложеното.
/// Смяната на произведеното количество връща нормите — корекциите, махнатите
/// и добавените материали отпадат, защото са в абсолютни количества.
pub async fn update(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let sub = auth_sub(&st, &headers)?;
    let company = company(&st, &headers).await?;
    let cur = load(&st, id, company).await?;
    if cur.get("status").and_then(|v| v.as_str()) != Some("draft") {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "завършена поръчка не се редактира"));
    }
    let obj = form::object(&body)?;
    let mut quantity = text(&cur, "quantity");
    let mut location_id = int_of(&cur, "location_id");
    let mut order_date = text(&cur, "order_date");
    let mut notes = text(&cur, "notes");
    if let Some(raw) = form::str_field(obj, "quantity")? {
        let q = qty_of(&raw)?;
        if dec::or0(&q) <= 0 {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "количеството трябва да е по-голямо от 0"));
        }
        quantity = q;
    }
    if let Some(loc) = form::i32_field(obj, "location_id")? {
        form::ensure_ref(&st.db, "company_locations", loc, company, "обектът").await?;
        location_id = loc;
    }
    if let Some(d) = form::str_field(obj, "order_date")? {
        order_date = d;
    }
    if let Some(n) = form::str_field(obj, "notes")? {
        notes = n;
    }
    let qty_changed = quantity != text(&cur, "quantity");
    invoice_read::exe(
        &st.db,
        &format!(
            "UPDATE production_orders SET quantity = {}, location_id = {location_id}, order_date = {}, notes = {} WHERE id = {id}",
            lit(&quantity), lit(&order_date), lit(&notes)
        ),
    )
    .await?;
    if qty_changed {
        let recipe = recipes::load_recipe(&st, int_of(&cur, "recipe_id"), company).await?;
        invoice_read::exe(&st.db, &format!("DELETE FROM production_order_lines WHERE order_id = {id}")).await?;
        copy_lines(&st, id, company, &recipe, &quantity).await?;
    } else if obj.contains_key("lines") {
        apply_lines(&st, id, company, &cur, obj).await?;
    }
    let after = load(&st, id, company).await?;
    let number = text(&after, "number");
    let summary = format!("Редактирана поръчка за производство {number} ({order_date}), к-во {quantity}");
    crate::audit::record(
        &st.db,
        company,
        &sub,
        "production_order",
        id,
        &number,
        "update",
        &summary,
        "",
        "0.00",
        Some(&cur),
        Some(&after),
    )
    .await;
    Ok(Json(load_with_audit(&st, id, company).await?))
}

struct LineUpd {
    line_id: i32,
    product_id: i32,
    name: String,
    unit: String,
    quantity: String,
    recipe_quantity: String,
    removed: i32,
    added: i32,
}

/// Корекции по редовете: съществуващ ред пази нормата си, нов артикул се
/// добавя извън рецептата. Ред от рецептата не се изтрива — маркира се „махнат“.
async fn apply_lines(st: &AppState, id: i32, company: i32, cur: &Value, obj: &serde_json::Map<String, Value>) -> Result<(), ApiError> {
    let arr = obj.get("lines").and_then(|v| v.as_array()).ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "lines трябва да е масив"))?;
    let current = cur.get("lines").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut seen: Vec<i32> = Vec::new();
    let mut active_any = false;
    let mut kept: Vec<i32> = Vec::new();
    let mut updates: Vec<LineUpd> = Vec::new();
    for el in arr {
        let line = el.as_object().ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "редът трябва да е обект"))?;
        let line_id = form::i32_field(line, "id")?.unwrap_or(0);
        let product_id = form::i32_field(line, "product_id")?.unwrap_or(0);
        if product_id <= 0 {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "ред без артикул"));
        }
        if seen.contains(&product_id) {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "един и същ артикул не може да е на два реда"));
        }
        seen.push(product_id);
        let quantity = qty_of(&form::required(form::str_field(line, "quantity")?, "quantity")?)?;
        if dec::or0(&quantity) < 0 {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "количеството не може да е отрицателно"));
        }
        let removed = form::flag_field(line, "removed")?.unwrap_or(0);
        if removed == 0 && dec::or0(&quantity) > 0 {
            active_any = true;
        }
        if line_id > 0 {
            let old = current
                .iter()
                .find(|c| c.get("id").and_then(|v| v.as_i64()) == Some(line_id as i64))
                .ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "редът не е от тази поръчка"))?;
            if old.get("product_id").and_then(|v| v.as_i64()).unwrap_or(0) != product_id as i64 {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "артикулът на съществуващ ред не се сменя"));
            }
            kept.push(line_id);
            updates.push(LineUpd {
                line_id,
                product_id,
                name: text(old, "product_name"),
                unit: text(old, "unit"),
                quantity,
                recipe_quantity: text(old, "recipe_quantity"),
                removed,
                added: old.get("added").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            });
        } else {
            form::ensure_ref(&st.db, "products", product_id, company, "артикулът").await?;
            let (name, unit) = product_info(st, product_id, company).await?;
            updates.push(LineUpd {
                line_id: 0,
                product_id,
                name,
                unit,
                quantity,
                recipe_quantity: "0".into(),
                removed,
                added: 1,
            });
        }
    }
    if !active_any {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "поне един материал трябва да остане с положително количество"));
    }
    for c in &current {
        if c.get("added").and_then(|v| v.as_i64()).unwrap_or(0) == 0 {
            let cid = c.get("id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            if !kept.contains(&cid) {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "ред от рецептата се маркира като махнат, не се изтрива"));
            }
        }
    }
    invoice_read::exe(&st.db, &format!("DELETE FROM production_order_lines WHERE order_id = {id}")).await?;
    for u in updates {
        let lid = if u.line_id > 0 { u.line_id } else { invoice_read::nid(&st.db, "production_order_lines").await? };
        invoice_read::exe(
            &st.db,
            &format!(
                "INSERT INTO production_order_lines (id, order_id, product_id, product_name, quantity, unit, unit_cost, amount, recipe_quantity, removed, added) \
                 VALUES ({lid}, {id}, {}, {}, {}, {}, '0.000000', '0.00', {}, {}, {})",
                u.product_id, lit(&u.name), lit(&u.quantity), lit(&u.unit), lit(&u.recipe_quantity), u.removed, u.added
            ),
        )
        .await?;
    }
    Ok(())
}

async fn product_info(st: &AppState, id: i32, company: i32) -> Result<(String, String), ApiError> {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT name, unit FROM products WHERE id = {id} AND company_id = {company}"),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "артикулът не е намерен"));
    };
    Ok((cell_str(row, 0), cell_str(row, 1)))
}

/// Преглед преди производство: Нужно–Налично–Липсва към датата, очаквана
/// себестойност и контировка. Нищо не се записва.
pub async fn preview(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
) -> Result<Json<Value>, ApiError> {
    let company = company(&st, &headers).await?;
    let cur = load(&st, id, company).await?;
    let order_date = text(&cur, "order_date");
    let location_id = int_of(&cur, "location_id");
    let output_qty = dec::or0(&text(&cur, "quantity"));
    let lines = cur.get("lines").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let (states, method) = stock_replay::states_before_production(&st.db, company, &order_date, id).await?;
    let rules = stock_rules::load(&st.db, company).await?;
    let mut rows = Vec::new();
    let mut costs: Vec<(i32, i128)> = Vec::new();
    let mut total = 0i128;
    let mut shortage = false;
    for line in &lines {
        if line.get("removed").and_then(|v| v.as_i64()).unwrap_or(0) != 0 {
            continue;
        }
        let pid = line.get("product_id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let need = dec::or0(&text(line, "quantity"));
        if pid <= 0 || need <= 0 {
            continue;
        }
        let mut stt = states.get(&pid).cloned().unwrap_or_default();
        let available = stock_replay::available_at(&stt, location_id, &method);
        let (cost, miss) = stock_replay::issue(&mut stt, need, location_id, &method);
        if miss > 0 {
            shortage = true;
        }
        let covered = need - miss;
        let unit = if covered > 0 { dec::div(cost, covered).unwrap_or(0) } else { 0 };
        total = dec::add(total, cost).unwrap_or(total);
        costs.push((pid, cost));
        rows.push(json!({
            "line_id": line.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
            "product_id": pid,
            "product_name": text(line, "product_name"),
            "need": dec::qty(need),
            "available": dec::qty(available),
            "missing": dec::qty(miss),
            "unit_cost": dec::text(unit, 6),
            "amount": dec::money(cost),
        }));
    }
    let (entries, entries_note) = expected_entries(&st, company, &rules, &text(&cur, "kind"), int_of(&cur, "output_product_id"), &costs, total).await?;
    let unit_cost = if output_qty > 0 { dec::text(dec::div(total, output_qty).unwrap_or(0), 6) } else { "0.000000".into() };
    Ok(Json(json!({
        "order_id": id,
        "order_date": order_date,
        "location_id": location_id,
        "output_quantity": text(&cur, "quantity"),
        "lines": rows,
        "total_cost": dec::money(total),
        "unit_cost": unit_cost,
        "shortage": shortage,
        "entries": entries,
        "entries_note": entries_note,
    })))
}

/// Очакваната контировка огледално на rewrite_production. Производство:
/// Дт разходна сметка / Кт материал, Дт 611 / Кт разходната сметка,
/// Дт продукция / Кт 611 (само материалите); полуфабрикатът е директен
/// 303→303. Комплектоване: само директни статии между складовете.
async fn expected_entries(st: &AppState, company: i32, rules: &[stock_rules::Rule], kind: &str, output_id: i32, costs: &[(i32, i128)], total: i128) -> Result<(Vec<Value>, String), ApiError> {
    let mut entries = Vec::new();
    if output_id <= 0 || total == 0 {
        return Ok((entries, String::new()));
    }
    let out = match stock_rules::named(&st.db, output_id, company).await {
        Ok(o) => o,
        Err(_) => return Ok((entries, "изходният артикул не е намерен".into())),
    };
    let rule = if kind == "kit_goods" {
        stock_rules::pair(rules, "goods", out.inventory, out.revenue)
    } else {
        stock_rules::pair(rules, "production", out.inventory, out.revenue)
    };
    let Some(rule) = rule else {
        return Ok((entries, format!("няма правило за изходния артикул {}", out.name)));
    };
    if kind == "production" && rule.clearing_account_id <= 0 {
        return Ok((entries, "правилото за продукция няма междинна сметка".into()));
    }
    let out_inv = posting::by_id(&st.db, company, out.inventory).await?;
    let clearing = if kind == "production" {
        Some(posting::by_id(&st.db, company, rule.clearing_account_id).await?)
    } else {
        None
    };
    let mut by_expense: Vec<(posting::Acct, i128)> = Vec::new();
    let mut mat_total = 0i128;
    for (pid, cost) in costs {
        if *cost == 0 {
            continue;
        }
        let Ok(mat) = stock_rules::named(&st.db, *pid, company).await else { continue };
        let expense = if kind == "production" {
            stock_rules::material_inventory(rules, mat.inventory).filter(|r| r.offset_account_id > 0)
        } else {
            None
        };
        if let Some(mr) = expense {
            let expense = posting::by_id(&st.db, company, mr.offset_account_id).await?;
            let inv = posting::by_id(&st.db, company, mat.inventory).await?;
            entries.push(entry_json(&expense, &inv, *cost));
            mat_total = dec::add(mat_total, *cost).unwrap_or(mat_total);
            match by_expense.iter_mut().find(|(a, _)| a.id == expense.id) {
                Some((_, sum)) => *sum = dec::add(*sum, *cost).unwrap_or(*sum),
                None => by_expense.push((expense, *cost)),
            }
        } else {
            let inv = posting::by_id(&st.db, company, mat.inventory).await?;
            entries.push(entry_json(&out_inv, &inv, *cost));
        }
    }
    if let Some(clearing) = &clearing {
        for (expense, sum) in &by_expense {
            entries.push(entry_json(clearing, expense, *sum));
        }
        if mat_total != 0 {
            entries.push(entry_json(&out_inv, clearing, mat_total));
        }
    }
    Ok((entries, String::new()))
}

fn entry_json(debit: &posting::Acct, credit: &posting::Acct, amount: i128) -> Value {
    json!({
        "debit_number": debit.number,
        "debit_name": debit.name,
        "credit_number": credit.number,
        "credit_name": credit.name,
        "amount": dec::money(amount),
    })
}

pub async fn delete(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
) -> Result<StatusCode, ApiError> {
    let sub = auth_sub(&st, &headers)?;
    let company = company(&st, &headers).await?;
    let cur = load(&st, id, company).await?;
    if cur.get("status").and_then(|v| v.as_str()) != Some("draft") {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "завършена поръчка не се изтрива"));
    }
    let number = text(&cur, "number");
    wipe(&st, id).await?;
    let summary = format!("Изтрита поръчка за производство {number}");
    crate::audit::record(
        &st.db,
        company,
        &sub,
        "production_order",
        id,
        &number,
        "delete",
        &summary,
        &text(&cur, "material_cost"),
        "",
        Some(&cur),
        None,
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn confirm(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
) -> Result<Json<Value>, ApiError> {
    let sub = auth_sub(&st, &headers)?;
    let company = company(&st, &headers).await?;
    let cur = load(&st, id, company).await?;
    if cur.get("status").and_then(|v| v.as_str()) == Some("completed") {
        return Err(api_err(StatusCode::CONFLICT, "поръчката е вече завършена"));
    }
    let location_id = int_of(&cur, "location_id");
    if location_id <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "нужен е складов обект"));
    }
    let output_id = int_of(&cur, "output_product_id");
    if output_id <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "липсва изходен артикул"));
    }
    let lines: Vec<Value> = cur
        .get("lines")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l.get("removed").and_then(|v| v.as_i64()).unwrap_or(0) == 0 && dec::or0(&text(l, "quantity")) > 0)
        .collect();
    if lines.is_empty() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "поръчката няма материали"));
    }
    let order_date = text(&cur, "order_date");
    periods::assert_open(&st.db, company, &order_date).await?;
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    if order_date > today {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "датата на производството не може да е бъдеща"));
    }
    stock_rules::check_production(&st.db, company, &text(&cur, "kind"), output_id, &lines).await?;
    let (states, method) = stock_replay::states_before_production(&st.db, company, &order_date, id).await?;
    for line in &lines {
        let pid = line.get("product_id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let need = dec::or0(&text(line, "quantity"));
        let mut stt = states.get(&pid).cloned().unwrap_or_default();
        let (_, miss) = stock_replay::issue(&mut stt, need, location_id, &method);
        if miss > 0 {
            return Err(api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("недостиг на {}: липсват {}", text(line, "product_name"), dec::qty(miss)),
            ));
        }
    }
    invoice_read::exe(
        &st.db,
        &format!("UPDATE production_orders SET status = 'completed', material_cost = '0.00', journal_entry_id = 0 WHERE id = {id}"),
    )
    .await?;
    if let Err(e) = stock_replay::rebuild(&st.db, company, "9999-12-31").await {
        let _ = invoice_read::exe(&st.db, &format!("UPDATE production_orders SET status = 'draft' WHERE id = {id}")).await;
        return Err(e);
    }
    let after = load(&st, id, company).await?;
    let number = text(&after, "number");
    let cost = text(&after, "material_cost");
    let summary = format!("Потвърдена поръчка за производство {number} ({order_date}), себестойност {cost}");
    crate::audit::record(
        &st.db,
        company,
        &sub,
        "production_order",
        id,
        &number,
        "post",
        &summary,
        "0.00",
        &cost,
        Some(&cur),
        Some(&after),
    )
    .await;
    Ok(Json(load_with_audit(&st, id, company).await?))
}

async fn product_name(st: &AppState, id: i32, company: i32) -> Result<String, ApiError> {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT name FROM products WHERE id = {id} AND company_id = {company}"),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "артикулът не е намерен"));
    };
    Ok(cell_str(row, 0))
}

async fn copy_lines(st: &AppState, order_id: i32, company: i32, recipe: &recipes::Recipe, order_qty: &str) -> Result<(), ApiError> {
    for line in &recipe.lines {
        let need = scale(&line.quantity, order_qty, &recipe.output_qty, &line.wastage);
        let name = product_name(st, line.product_id, company).await.unwrap_or_default();
        let id = invoice_read::nid(&st.db, "production_order_lines").await?;
        invoice_read::exe(
            &st.db,
            &format!(
                "INSERT INTO production_order_lines (id, order_id, product_id, product_name, quantity, unit, unit_cost, amount, recipe_quantity, removed, added) \
                 VALUES ({id}, {order_id}, {}, {}, {}, {}, '0.000000', '0.00', {}, 0, 0)",
                line.product_id, lit(&name), lit(&need), lit(&line.unit), lit(&need)
            ),
        )
        .await?;
    }
    Ok(())
}

fn scale(line_qty: &str, order_qty: &str, output_qty: &str, wastage: &str) -> String {
    let line = dec::or0(line_qty);
    let order = dec::or0(order_qty);
    let mut out = dec::or0(output_qty);
    if out <= 0 {
        out = dec::parse("1").unwrap_or(1);
    }
    let base = dec::div(dec::mul(line, order).unwrap_or(0), out).unwrap_or(0);
    let hundred = dec::parse("100").unwrap_or(1);
    let one = dec::parse("1").unwrap_or(1);
    let factor = dec::add(one, dec::div(dec::or0(wastage), hundred).unwrap_or(0)).unwrap_or(one);
    qty(dec::mul(base, factor).unwrap_or(0))
}

fn qty_of(raw: &str) -> Result<String, ApiError> {
    match dec::parse(raw) {
        Some(v) => Ok(qty(v)),
        None => Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалидна стойност")),
    }
}

async fn load(st: &AppState, id: i32, company: i32) -> Result<Value, ApiError> {
    if id <= 0 {
        return Err(api_err(StatusCode::BAD_REQUEST, "invalid id"));
    }
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE id = {id}")).await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "Поръчката не е намерена"));
    };
    if cell_i32_at(row, 11) != company {
        return Err(api_err(StatusCode::NOT_FOUND, "Поръчката не е намерена"));
    }
    one(st, row, true).await
}

async fn one(st: &AppState, row: &crate::db::Row, with_lines: bool) -> Result<Value, ApiError> {
    let id = cell_i32_at(row, 0);
    let mut item = json!({
        "id": id,
        "number": cell_str(row, 1),
        "recipe_id": cell_i32_at(row, 2),
        "output_product_id": cell_i32_at(row, 3),
        "quantity": cell_str(row, 4),
        "location_id": cell_i32_at(row, 5),
        "order_date": cell_str(row, 6),
        "status": cell_str(row, 7),
        "notes": cell_str(row, 8),
        "material_cost": cell_str(row, 9),
        "journal_entry_id": cell_i32_at(row, 10),
        "kind": cell_str(row, 12),
    });
    if with_lines {
        let rows = invoice_read::qry(
            &st.db,
            &format!(
                "SELECT id, product_id, product_name, quantity, unit, unit_cost, amount, recipe_quantity, removed, added \
                 FROM production_order_lines WHERE order_id = {id} ORDER BY id"
            ),
        )
        .await?;
        item["lines"] = json!(rows.iter().map(|r| json!({
            "id": cell_i32_at(r, 0),
            "product_id": cell_i32_at(r, 1),
            "product_name": cell_str(r, 2),
            "quantity": cell_str(r, 3),
            "unit": cell_str(r, 4),
            "unit_cost": cell_str(r, 5),
            "amount": cell_str(r, 6),
            "recipe_quantity": cell_str(r, 7),
            "removed": cell_i32_at(r, 8),
            "added": cell_i32_at(r, 9),
        })).collect::<Vec<_>>());
    }
    Ok(item)
}

async fn wipe(st: &AppState, id: i32) -> Result<(), ApiError> {
    invoice_read::exe(&st.db, &format!("DELETE FROM production_order_lines WHERE order_id = {id}")).await?;
    invoice_read::exe(&st.db, &format!("DELETE FROM production_orders WHERE id = {id}")).await
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn int_of(v: &Value, key: &str) -> i32 {
    v.get(key).and_then(|x| x.as_i64()).unwrap_or(0) as i32
}

async fn company(st: &AppState, headers: &HeaderMap) -> Result<i32, ApiError> {
    let sub = auth_sub(st, headers)?;
    let id = active_or_one(st, &sub).await?;
    if id <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "няма избрана активна фирма"));
    }
    Ok(id)
}
