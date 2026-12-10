//! Интеграционни тестове на производството срещу жив Octo: преглед
//! Нужно–Налично–Липсва, корекции на вложеното, недостиг и контировката
//! 60101 → 611 → 303. Без Octo на YTBUCH_DATABASE_URL тестовете се прескачат.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Value};

use crate::auth;
use crate::db::{self, Db};
use crate::dec;
use crate::form;
use crate::invoice_read;
use crate::mfg;
use crate::recipes;
use crate::{ApiError, AppState};

const MAT_CODE: &str = "TST-MFG-MAT";
const MAT2_CODE: &str = "TST-MFG-MAT2";
const OUT_CODE: &str = "TST-MFG-OUT";
const KIT_CODE: &str = "TST-MFG-KIT";
const G1_CODE: &str = "TST-MFG-G1";
const G2_CODE: &str = "TST-MFG-G2";
const PACK_CODE: &str = "TST-MFG-PACK";
const B_CODE: &str = "TST-MFG-B";
const OUT2_CODE: &str = "TST-MFG-OUT2";
const LOC_NAME: &str = "Тест Цех М";
const RECIPE_NAME: &str = "Тест Рецепта М";

struct Fix {
    st: AppState,
    headers: HeaderMap,
    company: i32,
    mat: i32,
    mat2: i32,
    out: i32,
    loc: i32,
    recipe: i32,
    date: String,
    fy: i32,
}

/// Дата в текущата финансова година (началните салдо да се виждат и при
/// пълното преизчисление), не бъдеща и в отворен месец — от декември назад.
async fn test_date(st: &AppState, company: i32) -> (String, i32) {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT fiscal_year_start_month, created_at FROM companies WHERE id = {company}"),
    )
    .await
    .expect("фирма");
    let sm = db::cell_i32_at(rows.first().expect("фирмата"), 0);
    let start = db::cell_str(rows.first().expect("фирмата"), 1).get(..7).unwrap_or("0000-00").to_string();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let (ty, tfy) = crate::stock_replay::fy_start(&today, sm);
    for month in (1..=12).rev() {
        let date = format!("{ty}-{month:02}-15");
        if date > today || &date[..7] < start.as_str() {
            continue;
        }
        let (y, fy) = crate::stock_replay::fy_start(&date, sm);
        if fy != tfy {
            continue;
        }
        let closed = invoice_read::qry(
            &st.db,
            &format!(
                "SELECT id FROM accounting_periods WHERE company_id = {company} AND year = {y} AND month = {month} AND status = 'closed'"
            ),
        )
        .await
        .unwrap_or_default();
        if !closed.is_empty() {
            continue;
        }
        let done = invoice_read::qry(
            &st.db,
            &format!(
                "SELECT id FROM journal_entries WHERE company_id = {company} AND document_type IN ('closing', 'stock_writeoff') AND entry_date >= {}",
                db::lit(&format!("{ty}-{month:02}-01"))
            ),
        )
        .await
        .unwrap_or_default();
        if done.is_empty() {
            return (date, y);
        }
    }
    panic!("няма отворен месец в текущата финансова година за теста");
}

async fn octo() -> Option<Db> {
    let url = std::env::var("YTBUCH_DATABASE_URL").unwrap_or_else(|_| {
        "host=127.0.0.1 port=1337 user=ydb password=ydbrocks dbname=ydb sslmode=disable".into()
    });
    match tokio::time::timeout(std::time::Duration::from_secs(5), Db::connect(&url, 2)).await {
        Ok(Ok(db)) => Some(db),
        _ => {
            eprintln!("SKIP: няма Octo на YTBUCH_DATABASE_URL");
            None
        }
    }
}

async fn auth_headers(st: &AppState) -> HeaderMap {
    let ver = crate::identity::by_login(&st.db, "superadmin")
        .await
        .expect("superadmin")
        .map(|u| u.ver)
        .unwrap_or(0);
    let token = auth::issue(&st.jwt_secret, "superadmin", ver).expect("jwt");
    let mut headers = HeaderMap::new();
    let value = format!("Bearer {token}").parse().expect("bearer");
    headers.insert(header::AUTHORIZATION, value);
    headers
}

async fn fixture() -> Option<Fix> {
    let db = octo().await?;
    db.migrate().await.expect("migrate");
    let st = AppState { db: Arc::new(db), jwt_secret: "mfg-test-secret".into() };
    let company = form::active_or_one(&st, "superadmin").await.expect("активна фирма");
    purge(&st, company).await;
    let (date, fy) = test_date(&st, company).await;
    let headers = auth_headers(&st).await;
    let a302 = account(&st, company, "302").await;
    let a303 = account(&st, company, "303").await;
    let a60101 = account(&st, company, "60101").await;
    let a611 = account(&st, company, "611").await;
    let a701 = account(&st, company, "701").await;
    // Демо фирмата може да носи стари материални правила 302→601 (от
    // integration-check). Тестът изисква аналитичната 60101 да е водеща.
    let _ = invoice_read::exe(
        &st.db,
        &format!(
            "DELETE FROM stock_account_rules WHERE company_id = {company} AND kind = 'material' \
             AND inventory_account_id = {a302} AND offset_account_id <> {a60101}"
        ),
    )
    .await;
    ensure_rule(&st, company, "material", a302, a60101, 0).await;
    ensure_rule(&st, company, "production", a303, a701, a611).await;
    let mat = product(&st, company, "Тест Материал М", MAT_CODE, a302, 0).await;
    let mat2 = product(&st, company, "Тест Материал 2 М", MAT2_CODE, a302, 0).await;
    let out = product(&st, company, "Тест Продукт М", OUT_CODE, a303, a701).await;
    let loc = location(&st, company).await;
    opening(&st, company, mat, "10", "100.00", a302, fy).await;
    opening(&st, company, mat2, "5", "10.00", a302, fy).await;
    let (_, Json(r)) = recipes::create(
        State(st.clone()),
        headers.clone(),
        Json(json!({
            "name": RECIPE_NAME,
            "output_product_id": out,
            "output_quantity": "1",
            "output_unit": "C62",
            "lines": [{"product_id": mat, "quantity": "2", "unit": "C62", "wastage_percent": "0"}],
        })),
    )
    .await
    .expect("рецепта");
    let recipe = r["id"].as_i64().expect("id на рецепта") as i32;
    Some(Fix { st, headers, company, mat, mat2, out, loc, recipe, date, fy })
}

async fn account(st: &AppState, company: i32, number: &str) -> i32 {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM accounts WHERE company_id = {company} AND number = {}", db::lit(number)),
    )
    .await
    .expect("сметкоплан");
    let row = rows.first().unwrap_or_else(|| panic!("няма сметка {number}"));
    db::cell_i32(row)
}

async fn ensure_rule(st: &AppState, company: i32, kind: &str, inventory: i32, offset: i32, clearing: i32) {
    let rows = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT id FROM stock_account_rules WHERE company_id = {company} AND kind = {} \
             AND inventory_account_id = {inventory} AND offset_account_id = {offset}",
            db::lit(kind)
        ),
    )
    .await
    .expect("правила");
    if !rows.is_empty() {
        return;
    }
    let id = invoice_read::nid(&st.db, "stock_account_rules").await.expect("id на правило");
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO stock_account_rules (id, company_id, kind, inventory_account_id, offset_account_id, clearing_account_id) \
             VALUES ({id}, {company}, {}, {inventory}, {offset}, {clearing})",
            db::lit(kind)
        ),
    )
    .await
    .expect("правило");
}

async fn product(st: &AppState, company: i32, name: &str, code: &str, inventory: i32, revenue: i32) -> i32 {
    let id = invoice_read::nid(&st.db, "products").await.expect("id на артикул");
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO products (id, company_id, name, code, description, unit, price, cost_price, \
             vat_rate, is_service, is_inventory, inventory_account_id, revenue_account_id, \
             stock_quantity, stock_value, is_active) \
             VALUES ({id}, {company}, {}, {}, '', 'C62', '0.00', '0.00', '20', 0, 1, {inventory}, {revenue}, '0', '0', 1)",
            db::lit(name),
            db::lit(code)
        ),
    )
    .await
    .expect("артикул");
    id
}

async fn location(st: &AppState, company: i32) -> i32 {
    let id = invoice_read::nid(&st.db, "company_locations").await.expect("id на обект");
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO company_locations (id, company_id, name, location_type, is_main) \
             VALUES ({id}, {company}, {}, 'warehouse', 0)",
            db::lit(LOC_NAME)
        ),
    )
    .await
    .expect("обект");
    id
}

async fn opening(st: &AppState, company: i32, pid: i32, qty: &str, debit: &str, account_id: i32, fy: i32) {
    let id = invoice_read::nid(&st.db, "opening_balances").await.expect("id на салдо");
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO opening_balances (id, company_id, fiscal_year, account_id, debit, credit, counterpart_id, product_id, quantity, description) \
             VALUES ({id}, {company}, {fy}, {account_id}, {}, '0', 0, {pid}, {}, 'тестово начално салдо')",
            db::lit(debit),
            db::lit(qty)
        ),
    )
    .await
    .expect("начално салдо");
}

async fn purge(st: &AppState, company: i32) {
    let mut pids = Vec::new();
    for code in [MAT_CODE, MAT2_CODE, OUT_CODE, KIT_CODE, G1_CODE, G2_CODE, PACK_CODE, B_CODE, OUT2_CODE] {
        let rows = invoice_read::qry(
            &st.db,
            &format!("SELECT id FROM products WHERE company_id = {company} AND code = {}", db::lit(code)),
        )
        .await
        .unwrap_or_default();
        for r in &rows {
            pids.push(db::cell_i32(r));
        }
    }
    for pid in &pids {
        let orders = invoice_read::qry(
            &st.db,
            &format!("SELECT id FROM production_orders WHERE company_id = {company} AND output_product_id = {pid}"),
        )
        .await
        .unwrap_or_default();
        for o in &orders {
            let oid = db::cell_i32(o);
            let entries = invoice_read::qry(
                &st.db,
                &format!("SELECT id FROM journal_entries WHERE company_id = {company} AND document_type = 'production' AND document_id = {oid}"),
            )
            .await
            .unwrap_or_default();
            for e in &entries {
                let _ = invoice_read::wipe_journal(&st.db, db::cell_i32(e)).await;
            }
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM production_order_lines WHERE order_id = {oid}")).await;
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM production_order_products WHERE order_id = {oid}")).await;
            let frows = invoice_read::qry(&st.db, &format!("SELECT path FROM production_files WHERE order_id = {oid}")).await.unwrap_or_default();
            for fr in &frows {
                let _ = tokio::fs::remove_file(db::cell_str(fr, 0)).await;
            }
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM production_files WHERE order_id = {oid}")).await;
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM audit_logs WHERE entity_type = 'production_order' AND entity_id = {oid}")).await;
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM production_orders WHERE id = {oid}")).await;
        }
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM opening_balances WHERE product_id = {pid}")).await;
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM inventory_lots WHERE product_id = {pid}")).await;
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM product_extra WHERE id = {pid}")).await;
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM products WHERE id = {pid}")).await;
    }
    for pid in &pids {
        let recipes = invoice_read::qry(
            &st.db,
            &format!("SELECT id FROM recipes WHERE company_id = {company} AND output_product_id = {pid}"),
        )
        .await
        .unwrap_or_default();
        for r in &recipes {
            let rid = db::cell_i32(r);
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM recipe_lines WHERE recipe_id = {rid}")).await;
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM recipes WHERE id = {rid}")).await;
        }
    }
    let _ = invoice_read::exe(
        &st.db,
        &format!("DELETE FROM company_locations WHERE company_id = {company} AND name = {}", db::lit(LOC_NAME)),
    )
    .await;
    let marked = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM journal_entries WHERE company_id = {company} AND document_number LIKE 'T-MFG-%'"),
    )
    .await
    .unwrap_or_default();
    for r in &marked {
        let _ = invoice_read::wipe_journal(&st.db, db::cell_i32(r)).await;
    }
    for dtype in ["mfg_monthly", "mfg_test"] {
        let entries = invoice_read::qry(
            &st.db,
            &format!("SELECT id FROM journal_entries WHERE company_id = {company} AND document_type = {}", db::lit(dtype)),
        )
        .await
        .unwrap_or_default();
        for e in &entries {
            let _ = invoice_read::wipe_journal(&st.db, db::cell_i32(e)).await;
        }
    }
    let _ = invoice_read::exe(&st.db, &format!("DELETE FROM mfg_monthly WHERE company_id = {company}")).await;
    let cards = invoice_read::qry(&st.db, &format!("SELECT id FROM mfg_cards WHERE company_id = {company}")).await.unwrap_or_default();
    for c in &cards {
        let cid = db::cell_i32(c);
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM mfg_card_products WHERE card_id = {cid}")).await;
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM mfg_cards WHERE id = {cid}")).await;
    }
    let _ = invoice_read::exe(&st.db, &format!("DELETE FROM mfg_overhead WHERE company_id = {company}")).await;
    let tr = invoice_read::qry(&st.db, &format!("SELECT id FROM internal_docs WHERE company_id = {company} AND number = 'T-MFG-TR'")).await.unwrap_or_default();
    for r in &tr {
        let did = db::cell_i32(r);
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM internal_doc_lines WHERE doc_id = {did}")).await;
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM internal_docs WHERE id = {did}")).await;
    }
    let _ = invoice_read::exe(&st.db, &format!("DELETE FROM company_locations WHERE company_id = {company} AND name = 'Тест Цех 2 М'")).await;
    if let Ok(rows) = invoice_read::qry(&st.db, &format!("SELECT settings FROM companies WHERE id = {company}")).await {
        if let Some(r) = rows.first() {
            let raw = db::cell_str(r, 0);
            if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw) {
                if v.get("location_priority").is_some() {
                    v.as_object_mut().map(|o| o.remove("location_priority"));
                    let _ = invoice_read::exe(&st.db, &format!("UPDATE companies SET settings = {} WHERE id = {company}", db::lit(&v.to_string()))).await;
                }
            }
        }
    }
}

async fn create_order(f: &Fix, qty: &str) -> Value {
    let (status, Json(v)) = mfg::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "recipe_id": f.recipe,
            "quantity": qty,
            "location_id": f.loc,
            "order_date": f.date,
            "notes": "тест",
        })),
    )
    .await
    .expect("поръчка");
    assert_eq!(status, StatusCode::CREATED);
    v
}

async fn preview(f: &Fix, oid: i32) -> Value {
    let Json(v) = mfg::preview(State(f.st.clone()), f.headers.clone(), Path(oid))
        .await
        .expect("преглед");
    v
}

async fn patch(f: &Fix, oid: i32, body: Value) -> Result<Value, ApiError> {
    mfg::update(State(f.st.clone()), f.headers.clone(), Path(oid), Json(body))
        .await
        .map(|Json(v)| v)
}

async fn confirm(f: &Fix, oid: i32) -> Result<Value, ApiError> {
    mfg::confirm(State(f.st.clone()), f.headers.clone(), Path(oid))
        .await
        .map(|Json(v)| v)
}

async fn sides(st: &AppState, company: i32, oid: i32) -> Vec<(String, String, i128)> {
    let entries = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM journal_entries WHERE company_id = {company} AND document_type = 'production' AND document_id = {oid}"),
    )
    .await
    .expect("дневник");
    let mut out = Vec::new();
    for e in &entries {
        let eid = db::cell_i32(e);
        let lines = invoice_read::qry(
            &st.db,
            &format!("SELECT account_number, direction, amount FROM journal_lines WHERE entry_id = {eid} ORDER BY id"),
        )
        .await
        .expect("редове");
        for l in &lines {
            out.push((db::cell_str(l, 0), db::cell_str(l, 1), dec::or0(&db::cell_str(l, 2))));
        }
    }
    out
}

async fn assert_stock(f: &Fix, pid: i32, qty: &str) {
    let rows = invoice_read::qry(
        &f.st.db,
        &format!("SELECT stock_quantity FROM products WHERE id = {pid}"),
    )
    .await
    .expect("склад");
    let row = rows.first().expect("артикулът липсва");
    assert_eq!(dec::or0(&db::cell_str(row, 0)), dec::or0(qty), "количеството не съвпада");
}

fn num(v: &Value, key: &str) -> i128 {
    dec::or0(v[key].as_str().unwrap_or(""))
}

/// Прегледът смята същата цена като преизчислението; корекцията важи за
/// поръчката, а смяната на броя продукти връща нормите. Недостигът спира
/// потвърждението. Контировката минава през разходната сметка 60101.
#[tokio::test]
async fn mfg_preview_correction_and_confirm() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };

    let order = create_order(&f, "3").await;
    let oid = order["id"].as_i64().expect("id") as i32;
    assert_eq!(order["status"].as_str(), Some("draft"));
    let mut line_id = order["lines"][0]["id"].as_i64().expect("ред") as i32;
    assert_eq!(num(&order["lines"][0], "quantity"), dec::or0("6"));
    assert_eq!(num(&order["lines"][0], "recipe_quantity"), dec::or0("6"));

    let p = preview(&f, oid).await;
    assert_eq!(p["shortage"].as_bool(), Some(false));
    assert_eq!(num(&p["lines"][0], "need"), dec::or0("6"));
    assert_eq!(num(&p["lines"][0], "available"), dec::or0("10"));
    assert_eq!(num(&p["lines"][0], "missing"), 0);
    assert_eq!(p["lines"][0]["unit_cost"].as_str(), Some("10.000000"));
    assert_eq!(p["total_cost"].as_str(), Some("60.00"));
    assert_eq!(p["unit_cost"].as_str(), Some("20.000000"));
    let entries = p["entries"].as_array().expect("контировка");
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["debit_number"].as_str(), Some("60101"));
    assert_eq!(entries[0]["credit_number"].as_str(), Some("302"));
    assert_eq!(entries[0]["amount"].as_str(), Some("60.00"));
    assert_eq!(entries[1]["debit_number"].as_str(), Some("611"));
    assert_eq!(entries[1]["credit_number"].as_str(), Some("60101"));
    assert_eq!(entries[2]["debit_number"].as_str(), Some("303"));
    assert_eq!(entries[2]["credit_number"].as_str(), Some("611"));
    assert_eq!(p["entries_note"].as_str(), Some(""));

    // корекция на фактически вложеното: нормата остава за историята
    let upd = patch(&f, oid, json!({"lines": [{"id": line_id, "product_id": f.mat, "quantity": "7"}]}))
        .await
        .expect("корекция");
    assert_eq!(num(&upd["lines"][0], "quantity"), dec::or0("7"));
    assert_eq!(num(&upd["lines"][0], "recipe_quantity"), dec::or0("6"));
    let p = preview(&f, oid).await;
    assert_eq!(p["total_cost"].as_str(), Some("70.00"));

    // смяна на произведеното количество → корекциите отпадат, нормите се връщат
    let upd = patch(&f, oid, json!({"quantity": "2"})).await.expect("смяна на к-во");
    line_id = upd["lines"][0]["id"].as_i64().expect("ред") as i32;
    assert_eq!(num(&upd["lines"][0], "quantity"), dec::or0("4"));
    assert_eq!(num(&upd["lines"][0], "recipe_quantity"), dec::or0("4"));

    // недостигът спира цялото производство
    patch(&f, oid, json!({"lines": [{"id": line_id, "product_id": f.mat, "quantity": "11"}]}))
        .await
        .expect("корекция над наличността");
    let p = preview(&f, oid).await;
    assert_eq!(p["shortage"].as_bool(), Some(true));
    assert_eq!(num(&p["lines"][0], "missing"), dec::or0("1"));
    let err = confirm(&f, oid).await.expect_err("недостигът трябва да спре");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(err.1["detail"].as_str().unwrap_or("").contains("недостиг"));

    // връщаме вложеното и потвърждаваме
    patch(&f, oid, json!({"lines": [{"id": line_id, "product_id": f.mat, "quantity": "4"}]}))
        .await
        .expect("корекция");
    let done = confirm(&f, oid).await.expect("потвърждение");
    assert_eq!(done["status"].as_str(), Some("completed"));
    assert_eq!(done["material_cost"].as_str(), Some("40.00"));
    assert_eq!(done["lines"][0]["amount"].as_str(), Some("40.00"));
    assert_eq!(done["lines"][0]["unit_cost"].as_str(), Some("10.000000"));
    let s = sides(&f.st, f.company, oid).await;
    assert_eq!(
        s,
        vec![
            ("60101".to_string(), "debit".to_string(), dec::or0("40.00")),
            ("302".to_string(), "credit".to_string(), dec::or0("40.00")),
            ("611".to_string(), "debit".to_string(), dec::or0("40.00")),
            ("60101".to_string(), "credit".to_string(), dec::or0("40.00")),
            ("303".to_string(), "debit".to_string(), dec::or0("40.00")),
            ("611".to_string(), "credit".to_string(), dec::or0("40.00")),
        ]
    );
    assert_stock(&f, f.mat, "6").await;
    assert_stock(&f, f.out, "2").await;

    // завършена поръчка не се редактира
    let err = patch(&f, oid, json!({"notes": "опит"})).await.expect_err("завършена");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);

    purge(&f.st, f.company).await;
}

/// Махнат материал от рецептата и добавен извън нея; guard-овете пазят
/// поне един положителен ред и уникалност на артикулите.
#[tokio::test]
async fn mfg_added_removed_and_guards() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };

    let order = create_order(&f, "1").await;
    let oid = order["id"].as_i64().expect("id") as i32;
    let line_id = order["lines"][0]["id"].as_i64().expect("ред") as i32;
    let gid = order["products"][0]["id"].as_i64().expect("група") as i32;

    // махаме рецептния ред и добавяме втори материал извън рецептата
    let upd = patch(
        &f,
        oid,
        json!({"lines": [
            {"id": line_id, "product_id": f.mat, "quantity": "2", "removed": 1},
            {"order_product_id": gid, "product_id": f.mat2, "quantity": "3"},
        ]}),
    )
    .await
    .expect("махнат + добавен");
    assert_eq!(upd["lines"].as_array().expect("редове").len(), 2);
    assert_eq!(upd["lines"][0]["removed"].as_i64(), Some(1));
    assert_eq!(upd["lines"][1]["added"].as_i64(), Some(1));
    let p = preview(&f, oid).await;
    assert_eq!(p["lines"].as_array().expect("редове").len(), 1);
    assert_eq!(p["lines"][0]["product_id"].as_i64(), Some(f.mat2 as i64));
    assert_eq!(p["total_cost"].as_str(), Some("6.00"));

    // добавен материал изчезва, когато се махне от списъка; рецептният се връща
    let upd = patch(
        &f,
        oid,
        json!({"lines": [{"id": line_id, "product_id": f.mat, "quantity": "2", "removed": 0}]}),
    )
    .await
    .expect("връщане");
    assert_eq!(upd["lines"].as_array().expect("редове").len(), 1);
    assert_eq!(upd["lines"][0]["added"].as_i64(), Some(0));

    // един и същ артикул на два реда се отказва
    let err = patch(
        &f,
        oid,
        json!({"lines": [
            {"id": line_id, "product_id": f.mat, "quantity": "2"},
            {"order_product_id": gid, "product_id": f.mat, "quantity": "1"},
        ]}),
    )
    .await
    .expect_err("дублиран артикул");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);

    // всички редове махнати/нула → отказ
    let err = patch(
        &f,
        oid,
        json!({"lines": [{"id": line_id, "product_id": f.mat, "quantity": "2", "removed": 1}]}),
    )
    .await
    .expect_err("няма активен материал");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);

    // ред от рецептата не може да се изпусне от списъка
    let err = patch(&f, oid, json!({"lines": [{"order_product_id": gid, "product_id": f.mat2, "quantity": "1"}]}))
        .await
        .expect_err("изпуснат рецептен ред");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);

    // потвърждение с добавения материал: само той влиза в себестойността
    patch(
        &f,
        oid,
        json!({"lines": [
            {"id": line_id, "product_id": f.mat, "quantity": "2", "removed": 1},
            {"order_product_id": gid, "product_id": f.mat2, "quantity": "3"},
        ]}),
    )
    .await
    .expect("махнат + добавен");
    let done = confirm(&f, oid).await.expect("потвърждение");
    assert_eq!(done["material_cost"].as_str(), Some("6.00"));
    let s = sides(&f.st, f.company, oid).await;
    assert_eq!(
        s,
        vec![
            ("60101".to_string(), "debit".to_string(), dec::or0("6.00")),
            ("302".to_string(), "credit".to_string(), dec::or0("6.00")),
            ("611".to_string(), "debit".to_string(), dec::or0("6.00")),
            ("60101".to_string(), "credit".to_string(), dec::or0("6.00")),
            ("303".to_string(), "debit".to_string(), dec::or0("6.00")),
            ("611".to_string(), "credit".to_string(), dec::or0("6.00")),
        ]
    );
    assert_stock(&f, f.mat, "10").await;
    assert_stock(&f, f.mat2, "2").await;

    purge(&f.st, f.company).await;
}
/// Комплектоване на стоки: статиите са директно между складовете,
/// без 60101 и 611; опаковка от 302 влиза в комплекта.
#[tokio::test]
async fn mfg_kitting_direct_entries() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let a304 = account(&f.st, f.company, "304").await;
    let a702 = account(&f.st, f.company, "702").await;
    let a302 = account(&f.st, f.company, "302").await;
    ensure_rule(&f.st, f.company, "goods", a304, a702, 0).await;
    let g1 = product(&f.st, f.company, "Тест Шоколад 1", G1_CODE, a304, a702).await;
    let g2 = product(&f.st, f.company, "Тест Шоколад 2", G2_CODE, a304, a702).await;
    let pack = product(&f.st, f.company, "Тест Кутия", PACK_CODE, a302, 0).await;
    let kit = product(&f.st, f.company, "Тест Пакет", KIT_CODE, a304, a702).await;
    opening(&f.st, f.company, g1, "10", "20.00", a304, f.fy).await;
    opening(&f.st, f.company, g2, "10", "15.00", a304, f.fy).await;
    opening(&f.st, f.company, pack, "10", "5.00", a302, f.fy).await;
    let (_, Json(r)) = recipes::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "name": "Тест Комплект М",
            "kind": "kit_goods",
            "output_product_id": kit,
            "output_quantity": "1",
            "lines": [
                {"product_id": g1, "quantity": "1", "unit": "C62"},
                {"product_id": g2, "quantity": "1", "unit": "C62"},
                {"product_id": pack, "quantity": "1", "unit": "C62"},
            ],
        })),
    )
    .await
    .expect("рецепта за комплектоване");
    let rid = r["id"].as_i64().expect("id") as i32;
    let (status, Json(order)) = mfg::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({"recipe_id": rid, "quantity": "10", "location_id": f.loc, "order_date": f.date})),
    )
    .await
    .expect("поръчка за комплектоване");
    assert_eq!(status, StatusCode::CREATED);
    let oid = order["id"].as_i64().expect("id") as i32;
    assert_eq!(order["kind"].as_str(), Some("kit_goods"));
    let p = preview(&f, oid).await;
    assert_eq!(p["total_cost"].as_str(), Some("40.00"));
    let entries = p["entries"].as_array().expect("контировка");
    assert_eq!(entries.len(), 3);
    assert!(entries.iter().all(|e| e["debit_number"].as_str() == Some("304")));
    assert!(entries.iter().all(|e| e["credit_number"].as_str() != Some("611")));
    let done = confirm(&f, oid).await.expect("комплектоване");
    assert_eq!(done["material_cost"].as_str(), Some("40.00"));
    let s = sides(&f.st, f.company, oid).await;
    assert_eq!(
        s,
        vec![
            ("304".to_string(), "debit".to_string(), dec::or0("20.00")),
            ("304".to_string(), "credit".to_string(), dec::or0("20.00")),
            ("304".to_string(), "debit".to_string(), dec::or0("15.00")),
            ("304".to_string(), "credit".to_string(), dec::or0("15.00")),
            ("304".to_string(), "debit".to_string(), dec::or0("5.00")),
            ("302".to_string(), "credit".to_string(), dec::or0("5.00")),
        ]
    );
    assert_stock(&f, kit, "10").await;
    assert_stock(&f, g1, "0").await;
    purge(&f.st, f.company).await;
}

/// Полуфабрикат: произведен по-рано същия ден продукт влиза в друга рецепта
/// с директна статия 303→303; през 60101/611 минават само материалите.
#[tokio::test]
async fn mfg_semi_finished_direct_transfer() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let a303 = account(&f.st, f.company, "303").await;
    let a701 = account(&f.st, f.company, "701").await;
    let a = create_order(&f, "1").await;
    let aid = a["id"].as_i64().expect("id") as i32;
    confirm(&f, aid).await.expect("производство на полуфабриката");
    let b = product(&f.st, f.company, "Тест Продукт Б", B_CODE, a303, a701).await;
    let (_, Json(r)) = recipes::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "name": "Тест Рецепта Б М",
            "output_product_id": b,
            "output_quantity": "1",
            "lines": [
                {"product_id": f.out, "quantity": "1", "unit": "C62"},
                {"product_id": f.mat, "quantity": "1", "unit": "C62"},
            ],
        })),
    )
    .await
    .expect("рецепта с полуфабрикат");
    let rid = r["id"].as_i64().expect("id") as i32;
    let (_, Json(order)) = mfg::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({"recipe_id": rid, "quantity": "1", "location_id": f.loc, "order_date": f.date})),
    )
    .await
    .expect("поръчка с полуфабрикат");
    let oid = order["id"].as_i64().expect("id") as i32;
    let p = preview(&f, oid).await;
    assert_eq!(p["shortage"].as_bool(), Some(false));
    assert_eq!(p["total_cost"].as_str(), Some("30.00"));
    let entries = p["entries"].as_array().expect("контировка");
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0]["debit_number"].as_str(), Some("303"));
    assert_eq!(entries[0]["credit_number"].as_str(), Some("303"));
    assert_eq!(entries[0]["amount"].as_str(), Some("20.00"));
    let done = confirm(&f, oid).await.expect("потвърждение");
    assert_eq!(done["material_cost"].as_str(), Some("30.00"));
    let s = sides(&f.st, f.company, oid).await;
    assert_eq!(
        s,
        vec![
            ("303".to_string(), "debit".to_string(), dec::or0("20.00")),
            ("303".to_string(), "credit".to_string(), dec::or0("20.00")),
            ("60101".to_string(), "debit".to_string(), dec::or0("10.00")),
            ("302".to_string(), "credit".to_string(), dec::or0("10.00")),
            ("611".to_string(), "debit".to_string(), dec::or0("10.00")),
            ("60101".to_string(), "credit".to_string(), dec::or0("10.00")),
            ("303".to_string(), "debit".to_string(), dec::or0("10.00")),
            ("611".to_string(), "credit".to_string(), dec::or0("10.00")),
        ]
    );
    assert_stock(&f, f.out, "0").await;
    assert_stock(&f, f.mat, "7").await;
    assert_stock(&f, b, "1").await;
    purge(&f.st, f.company).await;
}

/// Guard-ове на рецептата: дублирана съставка, самосъставка, втора активна
/// рецепта за продукт, вид срещу правилата; копието е неактивно; артикул в
/// рецепта/поръчка е защитен от триене.
#[tokio::test]
async fn mfg_recipe_guards_and_copy() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let dup = recipes::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "name": "Дублирана",
            "output_product_id": f.out,
            "lines": [
                {"product_id": f.mat, "quantity": "1"},
                {"product_id": f.mat, "quantity": "2"},
            ],
        })),
    )
    .await
    .expect_err("дублирана съставка");
    assert_eq!(dup.0, StatusCode::UNPROCESSABLE_ENTITY);
    let selfi = recipes::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "name": "Самосъставка",
            "output_product_id": f.out,
            "lines": [{"product_id": f.out, "quantity": "1"}],
        })),
    )
    .await
    .expect_err("самосъставка");
    assert_eq!(selfi.0, StatusCode::UNPROCESSABLE_ENTITY);
    let second = recipes::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "name": "Втора активна",
            "output_product_id": f.out,
            "lines": [{"product_id": f.mat, "quantity": "1"}],
        })),
    )
    .await
    .expect_err("втора активна рецепта");
    assert_eq!(second.0, StatusCode::UNPROCESSABLE_ENTITY);
    let wrongkind = recipes::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "name": "Грешен вид",
            "kind": "kit_goods",
            "output_product_id": f.out,
            "lines": [{"product_id": f.mat, "quantity": "1"}],
        })),
    )
    .await
    .expect_err("вид срещу правилата");
    assert_eq!(wrongkind.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, Json(c)) = recipes::copy(State(f.st.clone()), f.headers.clone(), Path(f.recipe))
        .await
        .expect("копие");
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(c["is_active"].as_i64(), Some(0));
    assert_eq!(c["lines"].as_array().expect("редове").len(), 1);
    let cid = c["id"].as_i64().expect("id") as i32;
    let act = recipes::update(
        State(f.st.clone()),
        f.headers.clone(),
        Path(cid),
        Json(json!({"is_active": 1})),
    )
    .await
    .expect_err("активиране при активна оригинална");
    assert_eq!(act.0, StatusCode::UNPROCESSABLE_ENTITY);
    let del = crate::master::product_delete(State(f.st.clone()), f.headers.clone(), Path(f.mat))
        .await
        .expect_err("защита от триене");
    assert_eq!(del.0, StatusCode::UNPROCESSABLE_ENTITY);
    purge(&f.st, f.company).await;
}

/// Няколко продукта в едно пускане: групи с отделни норми и себестойност,
/// един документ в дневника; недостиг в една група спира цялото пускане.
#[tokio::test]
async fn mfg_multi_product_one_document() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let a303 = account(&f.st, f.company, "303").await;
    let a701 = account(&f.st, f.company, "701").await;
    let out2 = product(&f.st, f.company, "Тест Продукт 2 М", OUT2_CODE, a303, a701).await;
    let (_, Json(r2)) = recipes::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "name": "Тест Рецепта 2 М",
            "output_product_id": out2,
            "output_quantity": "1",
            "lines": [{"product_id": f.mat, "quantity": "3", "unit": "C62"}],
        })),
    )
    .await
    .expect("втора рецепта");
    let rid2 = r2["id"].as_i64().expect("id") as i32;
    let (status, Json(order)) = mfg::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "products": [
                {"recipe_id": f.recipe, "quantity": "2"},
                {"recipe_id": rid2, "quantity": "1"},
            ],
            "location_id": f.loc,
            "order_date": f.date,
        })),
    )
    .await
    .expect("мулти-продуктова поръчка");
    assert_eq!(status, StatusCode::CREATED);
    let oid = order["id"].as_i64().expect("id") as i32;
    assert_eq!(order["products"].as_array().expect("групи").len(), 2);
    assert_eq!(order["lines"].as_array().expect("редове").len(), 2);
    let g1 = order["products"][0]["id"].as_i64().expect("група") as i32;
    let g2 = order["products"][1]["id"].as_i64().expect("група") as i32;
    let l2 = order["lines"][1]["id"].as_i64().expect("ред") as i32;
    let p = preview(&f, oid).await;
    assert_eq!(p["shortage"].as_bool(), Some(false));
    assert_eq!(p["total_cost"].as_str(), Some("70.00"));
    let gs = p["groups"].as_array().expect("групи");
    assert_eq!(gs.len(), 2);
    assert_eq!(gs[0]["total_cost"].as_str(), Some("40.00"));
    assert_eq!(gs[0]["unit_cost"].as_str(), Some("20.000000"));
    assert_eq!(gs[1]["total_cost"].as_str(), Some("30.00"));
    assert_eq!(gs[1]["unit_cost"].as_str(), Some("30.000000"));
    assert_eq!(p["entries"].as_array().expect("контировка").len(), 6);
    let done = confirm(&f, oid).await.expect("потвърждение");
    assert_eq!(done["material_cost"].as_str(), Some("70.00"));
    let entries = invoice_read::qry(
        &f.st.db,
        &format!("SELECT id FROM journal_entries WHERE company_id = {} AND document_type = 'production' AND document_id = {oid}", f.company),
    )
    .await
    .expect("дневник");
    assert_eq!(entries.len(), 1, "един документ за пускането");
    let s = sides(&f.st, f.company, oid).await;
    assert_eq!(s.len(), 12);
    assert_stock(&f, f.mat, "3").await;
    assert_stock(&f, f.out, "2").await;
    assert_stock(&f, out2, "1").await;
    // недостиг във втората група спира цялото пускане (нова чернова)
    let (_, Json(o2)) = mfg::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "products": [
                {"recipe_id": f.recipe, "quantity": "1"},
                {"recipe_id": rid2, "quantity": "3"},
            ],
            "location_id": f.loc,
            "order_date": f.date,
        })),
    )
    .await
    .expect("втора поръчка");
    let oid2 = o2["id"].as_i64().expect("id") as i32;
    let p2 = preview(&f, oid2).await;
    assert_eq!(p2["shortage"].as_bool(), Some(true));
    let err = confirm(&f, oid2).await.expect_err("недостиг");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
    let _ = (g1, g2, l2);
    purge(&f.st, f.company).await;
}

/// Месечно производство по примера от ръководството: прикачено производство
/// по рецепти + месечни количества, преки (заплати) и общи (наем) разходи,
/// незавършено производство 10%; един документ МЕСПР и връщане чрез unpost.
#[tokio::test]
async fn mfg_monthly_cards_and_run() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let a611 = account(&f.st, f.company, "611").await;
    let a60101 = account(&f.st, f.company, "60101").await;
    let a604 = account(&f.st, f.company, "604").await;
    let a609 = account(&f.st, f.company, "60202").await;
    let a401 = account(&f.st, f.company, "401").await;
    let month = f.date[..7].to_string();
    let mid = format!("{month}-10");
    let a302 = account(&f.st, f.company, "302").await;
    opening(&f.st, f.company, f.mat, "10", "100.00", a302, f.fy).await;
    // преки заплати и общ наем, осчетоводени през месеца
    for (acc, amount, no) in [(a604, "1000.00", "T-MFG-W"), (a609, "800.00", "T-MFG-R")] {
        let debit = crate::posting::by_id(&f.st.db, f.company, acc).await.expect("сметка");
        let credit = crate::posting::by_id(&f.st.db, f.company, a401).await.expect("сметка");
        crate::posting::write_entry(
            &f.st.db,
            f.company,
            &mid,
            "mfg_test",
            0,
            no,
            "тестов разход",
            0,
            "",
            &month,
            &[
                crate::posting::Side { account: debit, direction: "debit", amount: amount.into() },
                crate::posting::Side { account: credit, direction: "credit", amount: amount.into() },
            ],
        )
        .await
        .expect("ръчен запис");
    }
    // карта „Мебели“ по рецепти
    let (_, Json(card)) = crate::mfg_cards::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "name": "Тест Мебели",
            "kind": "recipes",
            "account_id": a611,
            "mat_account_id": a60101,
            "wages_account_id": a604,
            "products": [{"recipe_id": f.recipe}],
        })),
    )
    .await
    .expect("карта");
    let cid = card["id"].as_i64().expect("id") as i32;
    // общи разходи: наемът по 609
    crate::mfg_cards::overhead_put(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({"other_account_id": a609})),
    )
    .await
    .expect("общи разходи");
    // прикачено производство по рецепти през месеца
    let o = create_order(&f, "2").await;
    let oid = o["id"].as_i64().expect("id") as i32;
    confirm(&f, oid).await.expect("производство");
    // чернова за месеца и количества
    let (_, Json(m)) = crate::mfg_monthly::draft(State(f.st.clone()), f.headers.clone(), Json(json!({"month": month})))
        .await
        .expect("чернова");
    let mid_m = m["id"].as_i64().expect("id") as i32;
    let mut data = m["data"].clone();
    data["cards"][0]["products"][0]["quantity"] = json!("5");
    data["cards"][0]["wip_percent"] = json!("10");
    crate::mfg_monthly::update(State(f.st.clone()), f.headers.clone(), Path(mid_m), Json(json!({"data": data})))
        .await
        .expect("количества");
    // стъпка 7 чака стъпка 6
    let err = crate::stock_writeoff::run(&f.st.db, f.company, Some(&month), None)
        .await
        .expect_err("изписването чака производството");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(err.1["detail"].as_str().unwrap_or("").contains("стъпка 6"));
    let Json(p) = crate::mfg_monthly::preview(State(f.st.clone()), f.headers.clone(), Path(mid_m))
        .await
        .expect("преглед");
    let c0 = &p["cards"][0];
    assert_eq!(c0["materials"].as_str(), Some("140.00"));
    assert_eq!(c0["direct"].as_str(), Some("1000.00"));
    assert_eq!(c0["overhead_share"].as_str(), Some("800.00"));
    assert_eq!(c0["wip_begin"].as_str(), Some("0.00"));
    assert_eq!(c0["wip_end"].as_str(), Some("180.00"));
    assert_eq!(c0["to_products"].as_str(), Some("1720.00"));
    assert_eq!(p["total_cost"].as_str(), Some("1720.00"));
    let Json(done) = crate::mfg_monthly::run(State(f.st.clone()), f.headers.clone(), Path(mid_m))
        .await
        .expect("произвеждане");
    assert_eq!(done["status"].as_str(), Some("completed"));
    assert_eq!(done["total_cost"].as_str(), Some("1720.00"));
    let entries = invoice_read::qry(
        &f.st.db,
        &format!("SELECT id FROM journal_entries WHERE company_id = {} AND document_type = 'mfg_monthly'", f.company),
    )
    .await
    .expect("дневник");
    assert_eq!(entries.len(), 1);
    // незавършеното остава по 611 (документът е на последния ден на месеца)
    let y: i32 = month[..4].parse().expect("година");
    let mo: u32 = month[5..7].parse().expect("месец");
    let (ny, nm) = if mo == 12 { (y + 1, 1) } else { (y, mo + 1) };
    let last = (chrono::NaiveDate::from_ymd_opt(ny, nm, 1).expect("дата") - chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let bal = crate::mfg_monthly::prefix_balance_pub(&f.st.db, f.company, "611", "0000-01-01", &last).await.expect("салдо");
    assert_eq!(dec::money(bal), "180.00");
    // стъпките: 6 изпълнена; изписването вече минава; то спира unpost
    let Json(st6) = crate::closing::steps(
        State(f.st.clone()),
        f.headers.clone(),
        axum::extract::Query(crate::closing::MonthQ { year: Some(month[..4].to_string()), month: Some(month[5..7].to_string()) }),
    )
    .await
    .expect("стъпки");
    let s6 = st6["steps"].as_array().expect("стъпки").iter().find(|x| x["key"].as_str() == Some("production")).expect("6");
    assert_eq!(s6["status"].as_str(), Some("done"));
    crate::stock_writeoff::run(&f.st.db, f.company, Some(&month), None)
        .await
        .expect("изписване след производството");
    // ръчен stock_writeoff документ спира unpost (няма продажби в месеца)
    let a601 = account(&f.st, f.company, "60101").await;
    let a304 = account(&f.st, f.company, "304").await;
    let d = crate::posting::by_id(&f.st.db, f.company, a601).await.expect("сметка");
    let c = crate::posting::by_id(&f.st.db, f.company, a304).await.expect("сметка");
    let wo_id = crate::posting::write_entry(
        &f.st.db, f.company, &mid, "stock_writeoff", 0, "T-MFG-WO", "тестово изписване", 0, "", &month,
        &[
            crate::posting::Side { account: d, direction: "debit", amount: "1.00".into() },
            crate::posting::Side { account: c, direction: "credit", amount: "1.00".into() },
        ],
    )
    .await
    .expect("изписване");
    let err = crate::mfg_monthly::unpost(State(f.st.clone()), f.headers.clone(), Path(mid_m))
        .await
        .expect_err("изписани запаси спират unpost");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
    let _ = invoice_read::wipe_journal(&f.st.db, wo_id).await;
    // връщане на документа
    let Json(back) = crate::mfg_monthly::unpost(State(f.st.clone()), f.headers.clone(), Path(mid_m))
        .await
        .expect("unpost");
    assert_eq!(back["status"].as_str(), Some("draft"));
    let bal = crate::mfg_monthly::prefix_balance_pub(&f.st.db, f.company, "611", "0000-01-01", &last).await.expect("салдо");
    assert_eq!(dec::money(bal), "0.00");
    // skip: при съществуващ запис е 409; след триене на черновата минава
    let err = crate::mfg_monthly::skip(State(f.st.clone()), f.headers.clone(), Json(json!({"month": month})))
        .await
        .expect_err("вече има запис");
    assert_eq!(err.0, StatusCode::CONFLICT);
    let dst = crate::mfg_monthly::delete(State(f.st.clone()), f.headers.clone(), Path(mid_m))
        .await
        .expect("триене на чернова");
    assert_eq!(dst, StatusCode::NO_CONTENT);
    let (sst, Json(sk)) = crate::mfg_monthly::skip(State(f.st.clone()), f.headers.clone(), Json(json!({"month": month})))
        .await
        .expect("без производство");
    assert_eq!(sst, StatusCode::CREATED);
    assert_eq!(sk["status"].as_str(), Some("skipped"));
    crate::stock_writeoff::run(&f.st.db, f.company, Some(&month), None)
        .await
        .expect("изписване при маркиран месец");
    // рецепта в активна карта не се деактивира
    let err = recipes::update(State(f.st.clone()), f.headers.clone(), Path(f.recipe), Json(json!({"is_active": 0})))
        .await
        .expect_err("защита на рецепта");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
    let _ = cid;
    purge(&f.st, f.company).await;
}

/// Копие с днешна дата и чисти норми; unpost връща чернова и склада;
/// PDF протокол; прикачени файлове (качване, сваляне, триене, дублирано име).
#[tokio::test]
async fn mfg_copy_unpost_print_files() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let updir = std::env::temp_dir().join("ytbuch-uploads-test");
    std::env::set_var("YTBUCH_UPLOAD_DIR", &updir);
    let o = create_order(&f, "2").await;
    let oid = o["id"].as_i64().expect("id") as i32;
    confirm(&f, oid).await.expect("производство");
    let (status, Json(c)) = mfg::copy(State(f.st.clone()), f.headers.clone(), Path(oid))
        .await
        .expect("копие");
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(c["status"].as_str(), Some("draft"));
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    assert_eq!(c["order_date"].as_str(), Some(today.as_str()));
    assert_eq!(num(&c["lines"][0], "quantity"), dec::or0("4"));
    let cid = c["id"].as_i64().expect("id") as i32;
    // unpost на оригинала връща склада
    let Json(back) = mfg::unpost(State(f.st.clone()), f.headers.clone(), Path(oid))
        .await
        .expect("unpost");
    assert_eq!(back["status"].as_str(), Some("draft"));
    assert_stock(&f, f.mat, "10").await;
    assert_stock(&f, f.out, "0").await;
    // приключен месец спира unpost
    let a611 = account(&f.st, f.company, "611").await;
    let a401 = account(&f.st, f.company, "401").await;
    let debit = crate::posting::by_id(&f.st.db, f.company, a611).await.expect("сметка");
    let credit = crate::posting::by_id(&f.st.db, f.company, a401).await.expect("сметка");
    let month = f.date[..7].to_string();
    let eid = crate::posting::write_entry(
        &f.st.db,
        f.company,
        &format!("{month}-10"),
        "closing",
        0,
        "T-MFG-CLOSE",
        "тестово приключване",
        0,
        "",
        &month,
        &[
            crate::posting::Side { account: debit, direction: "debit", amount: "1.00".into() },
            crate::posting::Side { account: credit, direction: "credit", amount: "1.00".into() },
        ],
    )
    .await
    .expect("приключване");
    confirm(&f, oid).await.expect("повторно производство");
    let err = mfg::unpost(State(f.st.clone()), f.headers.clone(), Path(oid))
        .await
        .expect_err("приключен месец");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
    let _ = invoice_read::wipe_journal(&f.st.db, eid).await;
    // PDF протокол
    let resp = crate::mfg_print::print(
        State(f.st.clone()),
        f.headers.clone(),
        Path(oid),
        axum::extract::Query(crate::mfg_print::Q { format: Some("pdf".into()) }),
    )
    .await
    .expect("pdf");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()), Some("application/pdf"));
    for (fmt, mime) in [("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"), ("odt", "application/vnd.oasis.opendocument.text")] {
        let r = crate::mfg_print::print(
            State(f.st.clone()),
            f.headers.clone(),
            Path(oid),
            axum::extract::Query(crate::mfg_print::Q { format: Some(fmt.into()) }),
        )
        .await
        .expect("office");
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()), Some(mime));
        let b = axum::body::to_bytes(r.into_body(), 1_000_000).await.unwrap();
        assert!(b.starts_with(b"PK"), "{fmt} трябва да е zip пакет");
    }
    // файлове
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4 test");
    let (st, Json(file)) = crate::mfg_files::upload(
        State(f.st.clone()),
        f.headers.clone(),
        Path(oid),
        Json(json!({"name": "tech.pdf", "data": data})),
    )
    .await
    .expect("качване");
    assert_eq!(st, StatusCode::CREATED);
    let fid = file["id"].as_i64().expect("id") as i32;
    let err = crate::mfg_files::upload(
        State(f.st.clone()),
        f.headers.clone(),
        Path(oid),
        Json(json!({"name": "tech.pdf", "data": data})),
    )
    .await
    .expect_err("дублирано име");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
    let Json(lst) = crate::mfg_files::list(State(f.st.clone()), f.headers.clone(), Path(oid))
        .await
        .expect("списък");
    assert_eq!(lst["items"].as_array().expect("файлове").len(), 1);
    let dl = crate::mfg_files::download(State(f.st.clone()), f.headers.clone(), Path((oid, fid)))
        .await
        .expect("сваляне");
    assert_eq!(dl.status(), StatusCode::OK);
    let delst = crate::mfg_files::delete(State(f.st.clone()), f.headers.clone(), Path((oid, fid)))
        .await
        .expect("триене");
    assert_eq!(delst, StatusCode::NO_CONTENT);
    let _ = cid;
    purge(&f.st, f.company).await;
}

/// Сметка за изписване по избор на поръчката заменя тази от правилото.
#[tokio::test]
async fn mfg_writeoff_account_override() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let a60102 = account(&f.st, f.company, "60102").await;
    let (status, Json(o)) = mfg::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "recipe_id": f.recipe,
            "quantity": "1",
            "location_id": f.loc,
            "order_date": f.date,
            "writeoff_account_id": a60102,
        })),
    )
    .await
    .expect("поръчка със сметка за изписване");
    assert_eq!(status, StatusCode::CREATED);
    let oid = o["id"].as_i64().expect("id") as i32;
    assert_eq!(o["writeoff_account_id"].as_i64(), Some(a60102 as i64));
    let p = preview(&f, oid).await;
    assert_eq!(p["entries"][0]["debit_number"].as_str(), Some("60102"));
    confirm(&f, oid).await.expect("производство");
    let s = sides(&f.st, f.company, oid).await;
    assert_eq!(s[0], ("60102".to_string(), "debit".to_string(), dec::or0("20.00")));
    assert_eq!(s[1], ("302".to_string(), "credit".to_string(), dec::or0("20.00")));
    assert_eq!(s[2], ("611".to_string(), "debit".to_string(), dec::or0("20.00")));
    assert_eq!(s[3], ("60102".to_string(), "credit".to_string(), dec::or0("20.00")));
    purge(&f.st, f.company).await;
}

/// Над 200 реда статиите се разделят на няколко документа с /2, /3 …
#[tokio::test]
async fn mfg_chunked_documents() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let a60101 = account(&f.st, f.company, "60101").await;
    let acc = crate::posting::by_id(&f.st.db, f.company, a60101).await.expect("сметка");
    let sides: Vec<crate::posting::Side> = (0..201)
        .map(|i| crate::posting::Side { account: acc.clone(), direction: if i % 2 == 0 { "debit" } else { "credit" }, amount: "1.00".into() })
        .collect();
    let first = crate::stock_journal::write_chunked(&f.st.db, f.company, "mfg_test", 777, "T-CHUNK", &f.date, "тест разделяне", &sides)
        .await
        .expect("разделяне");
    assert!(first > 0);
    let entries = invoice_read::qry(
        &f.st.db,
        &format!("SELECT id, document_number FROM journal_entries WHERE company_id = {} AND document_type = 'mfg_test' AND document_id = 777 ORDER BY id", f.company),
    )
    .await
    .expect("дневник");
    assert_eq!(entries.len(), 2);
    assert_eq!(db::cell_str(&entries[0], 1), "T-CHUNK");
    assert_eq!(db::cell_str(&entries[1], 1), "T-CHUNK/2");
    crate::stock_journal::wipe_doc(&f.st.db, f.company, "mfg_test", 777).await.expect("триене");
    let left = invoice_read::qry(
        &f.st.db,
        &format!("SELECT id FROM journal_entries WHERE company_id = {} AND document_type = 'mfg_test' AND document_id = 777", f.company),
    )
    .await
    .expect("дневник");
    assert!(left.is_empty());
    purge(&f.st, f.company).await;
}


/// Приоритет на складовете: изписва от първия с наличност, остатъкът в следващия.
#[tokio::test]
async fn mfg_warehouse_priority() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let loc2 = invoice_read::nid(&f.st.db, "company_locations").await.expect("id");
    invoice_read::exe(
        &f.st.db,
        &format!(
            "INSERT INTO company_locations (id, company_id, name, location_type, is_main) VALUES ({loc2}, {}, 'Тест Цех 2 М', 'warehouse', 0)",
            f.company
        ),
    )
    .await
    .expect("обект 2");
    let did = invoice_read::nid(&f.st.db, "internal_docs").await.expect("id");
    invoice_read::exe(
        &f.st.db,
        &format!(
            "INSERT INTO internal_docs (id, company_id, number, doc_date, from_location_id, to_location_id, status, notes, handed_by, received_by) \
             VALUES ({did}, {}, 'T-MFG-TR', {}, 0, {loc2}, 'confirmed', 'тест', '', '')",
            f.company, db::lit(&f.date)
        ),
    )
    .await
    .expect("трансфер");
    let lid = invoice_read::nid(&f.st.db, "internal_doc_lines").await.expect("id");
    invoice_read::exe(
        &f.st.db,
        &format!(
            "INSERT INTO internal_doc_lines (id, doc_id, line_kind, product_id, asset_id, quantity, unit_cost, amount, description) \
             VALUES ({lid}, {did}, 'product', {}, 0, '10', '0', '0', 'тест')",
            f.mat
        ),
    )
    .await
    .expect("ред трансфер");
    invoice_read::exe(
        &f.st.db,
        &format!(
            "UPDATE companies SET settings = '{{\"location_priority\":[{loc2},{}]}}' WHERE id = {}",
            f.loc, f.company
        ),
    )
    .await
    .expect("приоритет");
    let o = create_order(&f, "2").await;
    let oid = o["id"].as_i64().expect("id") as i32;
    let p = preview(&f, oid).await;
    let src = p["lines"][0]["sources"].as_array().expect("източници");
    assert_eq!(src[0]["location_id"].as_i64(), Some(loc2 as i64));
    assert_eq!(num(&src[0], "quantity"), dec::or0("4"));
    confirm(&f, oid).await.expect("производство");
    let lots = invoice_read::qry(
        &f.st.db,
        &format!("SELECT quantity_remaining FROM inventory_lots WHERE product_id = {} AND location_id = {loc2}", f.mat),
    )
    .await
    .expect("партиди");
    let rem: i128 = lots.iter().map(|r| dec::or0(&db::cell_str(r, 0))).sum();
    assert_eq!(rem, dec::or0("6"));
    purge(&f.st, f.company).await;
}
