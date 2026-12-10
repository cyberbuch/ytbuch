//! Интеграционни тестове на фискалното ядро срещу жив Octo: фактура →
//! пост в дневника, склад WAC и ДДС дневник. Тестват се handler-ите и
//! `post_one`/`unpost_one` директно, без HTTP.
//! Без Octo на `YTBUCH_DATABASE_URL` (CI без база) всеки тест се
//! прескача — в тестовете има `let Some(...) else { return }`.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, HeaderMap};
use axum::Json;
use serde_json::{json, Value};

use crate::auth;
use crate::db::{self, Db};
use crate::dec;
use crate::form;
use crate::invoice_money;
use crate::invoice_post;
use crate::invoice_read;
use crate::invoices;
use crate::master;
use crate::stock_replay;
use crate::stock_rules;
use crate::stock_writeoff;
use crate::vat;
use crate::AppState;

/// Месец далеч от демо данните: периодът няма ред и е отворен,
/// а в ДДС дневника сме само ние.
const MONTH: &str = "2031-01";
const CP_NAME: &str = "Тест Фискален К";
const PROD_CODE: &str = "TST-FISCAL";
const BUY_NO: &str = "T-FISCAL-BUY";
const SELL_NO: &str = "T-FISCAL-SELL";
const MARK_NOS: &[&str] = &[BUY_NO, SELL_NO, "T-GA-BUY", "T-GA-SELL", "T-GB-BUY", "T-GB-SELL", "T-MAT-AUTO-BUY", "T-MAT-SELL-BUY", "T-MAT-SELL-OUT", "T-MARG-BUY", "T-MARG-SELL", "T-MARG-EXP-BUY", "T-MARG-EXP-SELL", "T-MARG-LOSS-BUY", "T-MARG-LOSS-SELL", "T-MARG-CN", "T-MARG-117", "T-MARG-117-P", "T-OSS-SELL", "T-OSS-CN", "T-OSS-AT", "T-VOP-SELL", "T-VOP-BUY", "T-VOP-VOD", "T-VOP-BAD", "T-VOP-MBUY", "T-VOP-MSELL", "T-VOP-OSS", "T-FX-SELL", "T-117-GOODS", "T-117-P"];
const MARK_CODES: &[&str] = &[PROD_CODE, "TST-GOODS-A", "TST-GOODS-B", "TST-MAT-AUTO", "TST-MAT-SELL"];

/// `next_id` е MAX(id)+1 — паралелните тестове биха разменили id-тата.
/// Всички тестове минават една по една през тази ключалка (и в mfg_check).
pub(crate) static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

struct Fixture {
    st: AppState,
    headers: HeaderMap,
    company: i32,
    counterpart: i32,
    product: i32,
}

/// Изчиства остатъци от прекъснат тест и вдига нови фикстури.
async fn fixture() -> Option<Fixture> {
    std::env::set_var("YTBUCH_UPLOAD_DIR", std::env::temp_dir().join("ytbuch-uploads-test"));
    let db = octo().await?;
    db.migrate().await.expect("migrate");
    let st = AppState {
        db: Arc::new(db),
        jwt_secret: "fiscal-test-secret".into(),
    };
    purge(&st).await;
    let company = form::active_or_one(&st, "superadmin")
        .await
        .expect("активна фирма");
    let inventory = account_id(&st, company, "304").await;
    let revenue = account_id(&st, company, "702").await;
    ensure_goods(&st, company, inventory, revenue).await;
    let counterpart = invoice_read::nid(&st.db, "counterparts")
        .await
        .expect("id на контрагент");
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO counterparts (id, company_id, name, counterpart_type, eik, vat_number, \
             address, city, post_code, country, contact_person) \
             VALUES ({counterpart}, {company}, {}, 'company', '999999999', '', '', '', '', 'BG', '')",
            db::lit(CP_NAME)
        ),
    )
    .await
    .expect("контрагент");
    let product = invoice_read::nid(&st.db, "products").await.expect("id на стока");
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO products (id, company_id, name, code, description, unit, price, cost_price, \
             vat_rate, is_service, is_inventory, inventory_account_id, revenue_account_id, \
             stock_quantity, stock_value, is_active) \
             VALUES ({product}, {company}, 'Тест Артикул', {}, '', 'C62', '5.00', '5.00', '20', 0, 1, {inventory}, {revenue}, '0', '0', 1)",
            db::lit(PROD_CODE)
        ),
    )
    .await
    .expect("стока");
    let headers = auth_headers(&st).await;
    Some(Fixture {
        st,
        headers,
        company,
        counterpart,
        product,
    })
}

/// Триема всичко с нашите маркери: фактури, дневник, склад, фикстури.
/// Трие се и в началото, и в края — тестът оцелява при рестарт.
async fn account_id(st: &AppState, company: i32, number: &str) -> i32 {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM accounts WHERE company_id = {company} AND number = {}", db::lit(number)),
    )
    .await
    .expect("сметкоплан");
    let row = rows.first().unwrap_or_else(|| panic!("няма сметка {number}"));
    db::cell_i32(row)
}

/// Стъпка 6 без производство — изписването на запаси я изчаква.
async fn skip_month(st: &AppState, month: &str) {
    let headers = auth_headers(st).await;
    let _ = crate::mfg_monthly::skip(State(st.clone()), headers, Json(json!({"month": month}))).await;
}

async fn ensure_goods(st: &AppState, company: i32, inventory: i32, offset: i32) -> Option<i32> {
    let rows = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT id FROM stock_account_rules WHERE company_id = {company} AND kind = 'goods' \
             AND inventory_account_id = {inventory} AND offset_account_id = {offset}"
        ),
    )
    .await
    .expect("правила");
    if !rows.is_empty() {
        return None;
    }
    let id = invoice_read::nid(&st.db, "stock_account_rules").await.expect("id на правило");
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO stock_account_rules (id, company_id, kind, inventory_account_id, offset_account_id, clearing_account_id) \
             VALUES ({id}, {company}, 'goods', {inventory}, {offset}, 0)"
        ),
    )
    .await
    .expect("правило за стоки");
    Some(id)
}

async fn purge(st: &AppState) {
    for number in MARK_NOS {
        let rows = invoice_read::qry(
            &st.db,
            &format!("SELECT id FROM invoices WHERE number = {}", db::lit(number)),
        )
        .await;
        for row in rows.unwrap_or_default() {
            let id = db::cell_i32(&row);
            let entries = invoice_read::qry(
                &st.db,
                &format!("SELECT id FROM journal_entries WHERE document_id = {id}"),
            )
            .await
            .unwrap_or_default();
            for entry in entries {
                let entry_id = db::cell_i32(&entry);
                let _ = invoice_read::wipe_journal(&st.db, entry_id).await;
            }
            let lids = invoice_read::qry(&st.db, &format!("SELECT id FROM invoice_lines WHERE invoice_id = {id}")).await.unwrap_or_default();
            for lr in &lids {
                let _ = invoice_read::exe(&st.db, &format!("DELETE FROM invoice_line_vat_operation WHERE id = {}", db::cell_i32(lr))).await;
            }
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM invoice_vat_operation WHERE id = {id}")).await;
            let _ = invoice_read::wipe_invoice(&st.db, id).await;
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM invoice_oss WHERE id = {id}")).await;
            let _ = invoice_read::exe(
                &st.db,
                &format!("DELETE FROM audit_logs WHERE entity_type = 'invoice' AND entity_id = {id}"),
            )
            .await;
        }
        let _ = invoice_read::exe(
            &st.db,
            &format!("DELETE FROM audit_logs WHERE entity_number = {}", db::lit(number)),
        )
        .await;
    }
    let codes = MARK_CODES.iter().map(|code| db::lit(code)).collect::<Vec<_>>().join(", ");
    let products = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM products WHERE code IN ({codes})"),
    )
    .await
    .unwrap_or_default();
    for row in products {
        let id = db::cell_i32(&row);
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM inventory_lots WHERE product_id = {id}")).await;
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM product_extra WHERE id = {id}")).await;
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM products WHERE id = {id}")).await;
    }
    let counterparts = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM counterparts WHERE name = {}", db::lit(CP_NAME)),
    )
    .await
    .unwrap_or_default();
    for row in counterparts {
        let id = db::cell_i32(&row);
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM counterparts WHERE id = {id}")).await;
    }
    if let Ok(company) = form::active_or_one(st, "superadmin").await {
        let rows = invoice_read::qry(
            &st.db,
            &format!(
                "SELECT id FROM journal_entries WHERE company_id = {company} AND document_type = 'stock_writeoff' \
                 AND document_number IN ('2032-02', '2032-03')",
            ),
        )
        .await
        .unwrap_or_default();
        for row in rows {
            let _ = invoice_read::wipe_journal(&st.db, db::cell_i32(&row)).await;
        }
        stock_replay::rebuild(&st.db, company, "9999-12-31").await.expect("преизчисление след теста");
    }
    if let Ok(company) = form::active_or_one(st, "superadmin").await {
        let _ = invoice_read::exe(
            &st.db,
            &format!("DELETE FROM mfg_monthly WHERE company_id = {company} AND month IN ('2032-02', '2032-03')"),
        )
        .await;
        let mp = invoice_read::qry(&st.db, &format!("SELECT journal_entry_id FROM margin_protocols WHERE company_id = {company}")).await.unwrap_or_default();
        for r in &mp {
            let eid = db::cell_i32_at(r, 0);
            if eid > 0 {
                let _ = crate::journal_files::remove_for_entry(&st.db, eid).await;
                let _ = invoice_read::wipe_journal(&st.db, eid).await;
            }
        }
        let mj = invoice_read::qry(&st.db, &format!("SELECT id FROM journal_entries WHERE company_id = {company} AND document_type = 'margin_protocol'")).await.unwrap_or_default();
        for r in &mj {
            let eid = db::cell_i32(r);
            let _ = crate::journal_files::remove_for_entry(&st.db, eid).await;
            let _ = invoice_read::wipe_journal(&st.db, eid).await;
        }
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM margin_protocols WHERE company_id = {company}")).await;
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM oss_returns WHERE company_id = {company}")).await;
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM vat_operations WHERE company_id = {company} AND (name LIKE 'Тест%' OR name LIKE 'OSS DE%')")).await;
        let od = invoice_read::qry(&st.db, &format!("SELECT id, journal_entry_id FROM oss_declarations WHERE company_id = {company}")).await.unwrap_or_default();
        for r in &od {
            let eid = db::cell_i32_at(r, 1);
            if eid > 0 {
                let _ = invoice_read::wipe_journal(&st.db, eid).await;
            }
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM oss_declarations WHERE id = {}", db::cell_i32_at(r, 0))).await;
        }
        let oss = invoice_read::qry(&st.db, &format!("SELECT id FROM oss_reports WHERE company_id = {company}")).await.unwrap_or_default();
        for r in &oss {
            let oid = db::cell_i32(r);
            let _ = crate::stock_journal::wipe_doc(&st.db, company, "oss_report", oid).await;
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM oss_report_lines WHERE report_id = {oid}")).await;
            let _ = invoice_read::exe(&st.db, &format!("DELETE FROM oss_reports WHERE id = {oid}")).await;
        }
        let _ = invoice_read::exe(&st.db, &format!("DELETE FROM opening_balances WHERE company_id = {company} AND description = 'тест марж'")).await;
    }
}

async fn create_invoice(
    f: &Fixture,
    number: &str,
    direction: &str,
    doc_type: &str,
    qty: &str,
    price: &str,
    net: &str,
    vat: &str,
    total: &str,
    date: &str,
) -> i32 {
    let body = json!({
        "direction": direction,
        "document_type": doc_type,
        "number": number,
        "issue_date": date,
        "due_date": date,
        "accounting_month": &date[..7],
        "counterpart_id": f.counterpart,
        "lines": [{
            "product_id": f.product,
            "quantity": qty,
            "unit_price": price,
            "vat_rate": "20",
            "net_amount": net,
            "vat_amount": vat,
            "total_amount": total,
        }],
    });
    let (code, Json(value)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(body))
        .await
        .expect("фактурата не се създава");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    value["id"].as_i64().expect("id на фактура") as i32
}

/// Редовете в дневника на дадена фактура: (сметка, посока, стотини).
async fn journal_cents(f: &Fixture, inv_id: i32) -> Vec<(String, String, i64)> {
    let rows = invoice_read::qry(
        &f.st.db,
        &format!(
            "SELECT l.account_number, l.direction, l.amount FROM journal_lines l, journal_entries e \
             WHERE l.entry_id = e.id AND e.document_id = {inv_id}"
        ),
    )
    .await
    .expect("дневникът не се чете");
    rows.iter()
        .map(|r| {
            (
                db::cell_str(r, 0),
                db::cell_str(r, 1),
                invoice_money::cents(&db::cell_str(r, 2)).unwrap_or(0),
            )
        })
        .collect()
}

async fn assert_journal(f: &Fixture, inv_id: i32, expected: &[(&str, &str, i64)]) {
    let mut got = journal_cents(f, inv_id).await;
    got.sort();
    let mut want: Vec<(String, String, i64)> = expected
        .iter()
        .map(|(n, d, c)| (n.to_string(), d.to_string(), *c))
        .collect();
    want.sort();
    assert_eq!(got, want, "дневникът на фактура {inv_id} не съвпада");
}

async fn assert_stock(f: &Fixture, qty: &str, value: &str) {
    let rows = invoice_read::qry(
        &f.st.db,
        &format!("SELECT stock_quantity, stock_value FROM products WHERE id = {}", f.product),
    )
    .await
    .expect("складът не се чете");
    let row = rows.first().expect("стоката липсва");
    assert_eq!(
        dec::or0(&db::cell_str(row, 0)),
        dec::or0(qty),
        "количеството не съвпада"
    );
    assert_eq!(dec::or0(&db::cell_str(row, 1)), dec::or0(value), "стойността не съвпада");
}

/// Покупка 11 (10 × 5.00 = 50 + ДДС 10 = 60), продажба 01 (4 × 10.00 =
/// 40 + ДДС 8 = 48). Себестойността не е на фактурата. След покупката
/// остават 10 бр. за 50. След продажбата 6 бр. за 30. Отпостът на
/// покупката минава: картичката се сглобява наново и става нула.
#[tokio::test]
async fn fiscal_post_and_unpost_wac() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };

    let buy = create_invoice(&f, BUY_NO, "in", "11", "10", "5.00", "50.00", "10.00", "60.00", "2031-01-10").await;
    let detail_buy = invoice_read::detail(&f.st, "superadmin", buy).await.expect("детайли на покупката");
    assert!(!detail_buy["created_by"].as_str().unwrap_or("").is_empty(), "липсва съставил");
    assert!(!detail_buy["created_at"].as_str().unwrap_or("").is_empty(), "липсва timestamp");
    assert_eq!(detail_buy["audit_history"].as_array().map(|a| a.len()).unwrap_or(0), 1);
    let posted = invoice_post::post_one(&f.st, f.company, buy).await.expect("постът на покупката");
    assert_eq!(posted["document_number"].as_str(), Some(BUY_NO));
    assert_journal(
        &f,
        buy,
        &[
            ("304", "debit", 5000),
            ("4531", "debit", 1000),
            ("401", "credit", 6000),
        ],
    )
    .await;
    assert_stock(&f, "10", "50").await;

    let sell = create_invoice(&f, SELL_NO, "out", "01", "4", "10.00", "40.00", "8.00", "48.00", "2031-01-10").await;
    let upd_body = json!({
        "lines": [{
            "product_id": f.product,
            "quantity": "4",
            "unit_price": "10.00",
            "vat_rate": "20",
            "net_amount": "40.00",
            "vat_amount": "8.00",
            "total_amount": "48.00",
        }],
        "notes": "редактирана чернова"
    });
    let Json(upd_val) = invoices::update(
        State(f.st.clone()),
        f.headers.clone(),
        axum::extract::Path(sell),
        Json(upd_body),
    )
    .await
    .expect("редакция на чернова");
    assert_eq!(upd_val["edit_count"].as_i64(), Some(1));
    assert_eq!(upd_val["audit_history"].as_array().map(|a| a.len()), Some(2));
    invoice_post::post_one(&f.st, f.company, sell).await.expect("постът на продажбата");
    assert_journal(
        &f,
        sell,
        &[
            ("411", "debit", 4800),
            ("702", "credit", 4000),
            ("4532", "credit", 800),
        ],
    )
    .await;
    assert_stock(&f, "6", "30").await;

    invoice_post::unpost_one(&f.st, f.company, sell).await.expect("връщането на продажбата");
    assert_journal(&f, sell, &[]).await;
    assert_stock(&f, "10", "50").await;
    invoice_post::unpost_one(&f.st, f.company, buy).await.expect("връщането на покупката");
    assert_journal(&f, buy, &[]).await;
    assert_stock(&f, "0", "0").await;

    purge(&f.st).await;
}

/// ДДС дневникът и файловете за НАП събират постнатите фактури на месеца.
#[tokio::test]
async fn fiscal_vat_register_and_files() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };

    let buy = create_invoice(&f, BUY_NO, "in", "11", "10", "5.00", "50.00", "10.00", "60.00", "2031-01-10").await;
    let sell = create_invoice(&f, SELL_NO, "out", "01", "4", "10.00", "40.00", "8.00", "48.00", "2031-01-10").await;
    invoice_post::post_one(&f.st, f.company, buy).await.expect("постът на покупката");
    invoice_post::post_one(&f.st, f.company, sell).await.expect("постът на продажбата");

    let packed = vat::pack(&f.st, &f.headers, MONTH).await.expect("ДДС дневникът не се събира");
    let body = packed.body.to_string();
    assert!(body.contains(BUY_NO), "регистърът не съдържа покупката {BUY_NO}");
    assert!(body.contains(SELL_NO), "регистърът не съдържа продажбата {SELL_NO}");
    let pok = String::from_utf8_lossy(&packed.pok);
    let pro = String::from_utf8_lossy(&packed.pro);
    assert!(pok.contains(BUY_NO), "POKUPKI.TXT не съдържа {BUY_NO}");
    assert!(pro.contains(SELL_NO), "PRODAGBI.TXT не съдържа {SELL_NO}");

    purge(&f.st).await;
}

fn with_product(f: &Fixture, product: i32) -> Fixture {
    Fixture {
        st: f.st.clone(),
        headers: f.headers.clone(),
        company: f.company,
        counterpart: f.counterpart,
        product,
    }
}

async fn insert_goods(f: &Fixture, code: &str, name: &str, inventory: i32, revenue: i32) -> i32 {
    let product = invoice_read::nid(&f.st.db, "products").await.expect("id на стока");
    invoice_read::exe(
        &f.st.db,
        &format!(
            "INSERT INTO products (id, company_id, name, code, description, unit, price, cost_price, \
             vat_rate, is_service, is_inventory, inventory_account_id, revenue_account_id, \
             stock_quantity, stock_value, is_active) \
             VALUES ({product}, {}, {}, {}, '', 'C62', '10.00', '0', '20', 0, 1, {inventory}, {revenue}, '0', '0', 1)",
            f.company,
            db::lit(name),
            db::lit(code)
        ),
    )
    .await
    .expect("стока");
    product
}

async fn stock_pair(f: &Fixture, product: i32) -> (i128, i128) {
    let rows = invoice_read::qry(
        &f.st.db,
        &format!("SELECT stock_quantity, stock_value FROM products WHERE id = {product}"),
    )
    .await
    .expect("склад");
    let row = rows.first().expect("стоката липсва");
    (dec::or0(&db::cell_str(row, 0)), dec::or0(&db::cell_str(row, 1)))
}

async fn writeoff_cents(f: &Fixture, month: &str) -> Vec<(String, String, i64)> {
    let rows = invoice_read::qry(
        &f.st.db,
        &format!(
            "SELECT l.account_number, l.direction, l.amount FROM journal_lines l, journal_entries e \
             WHERE l.entry_id = e.id AND e.company_id = {} AND e.document_type = 'stock_writeoff' \
             AND e.document_number = {}",
            f.company,
            db::lit(month)
        ),
    )
    .await
    .expect("изписване");
    rows.iter()
        .map(|r| {
            (
                db::cell_str(r, 0),
                db::cell_str(r, 1),
                invoice_money::cents(&db::cell_str(r, 2)).unwrap_or(0),
            )
        })
        .collect()
}

/// Две правила за стоки. Продажбата влиза преди доставка с по-ранна дата.
/// След преизчислението количеството е доставка минус продажба, а изписването
/// е по доставната цена и по правилото на артикула. Вторият пуск не удвоява.
#[tokio::test]
async fn fiscal_writeoff_two_rules_out_of_order() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };

    skip_month(&f.st, "2032-02").await;
    let empty = stock_writeoff::run(&f.st.db, 999999, Some("2032-02"), None)
        .await
        .expect_err("фирма без правила");
    assert_eq!(empty.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        empty.1["detail"].as_str(),
        Some("няма правила за склада — добавете ги в настройки, таб Склад")
    );

    let a_inv = account_id(&f.st, f.company, "304").await;
    let a_off = account_id(&f.st, f.company, "702").await;
    let b_inv = account_id(&f.st, f.company, "303").await;
    let b_off = account_id(&f.st, f.company, "701").await;
    ensure_goods(&f.st, f.company, a_inv, a_off).await;
    let extra_b = ensure_goods(&f.st, f.company, b_inv, b_off).await;
    let a = insert_goods(&f, "TST-GOODS-A", "Тест Стока А", a_inv, a_off).await;
    let b = insert_goods(&f, "TST-GOODS-B", "Тест Стока Б", b_inv, b_off).await;
    let fa = with_product(&f, a);
    let fb = with_product(&f, b);

    let a_sell = create_invoice(&fa, "T-GA-SELL", "out", "01", "2", "10.00", "20.00", "4.00", "24.00", "2032-02-20").await;
    invoice_post::post_one(&f.st, f.company, a_sell).await.expect("продажба А преди доставката");
    assert_eq!(stock_pair(&f, a).await, (dec::or0("0"), dec::or0("0")));

    let b_sell = create_invoice(&fb, "T-GB-SELL", "out", "01", "1", "10.00", "10.00", "2.00", "12.00", "2032-02-18").await;
    invoice_post::post_one(&f.st, f.company, b_sell).await.expect("продажба Б преди доставката");

    let a_buy = create_invoice(&fa, "T-GA-BUY", "in", "11", "5", "4.00", "20.00", "4.00", "24.00", "2032-02-05").await;
    invoice_post::post_one(&f.st, f.company, a_buy).await.expect("доставка А с по-ранна дата");
    assert_eq!(stock_pair(&f, a).await, (dec::or0("3"), dec::or0("12")));

    let b_buy = create_invoice(&fb, "T-GB-BUY", "in", "11", "3", "6.00", "18.00", "3.60", "21.60", "2032-02-01").await;
    invoice_post::post_one(&f.st, f.company, b_buy).await.expect("доставка Б с по-ранна дата");
    assert_eq!(stock_pair(&f, b).await, (dec::or0("2"), dec::or0("12")));

    let posted = stock_writeoff::run(&f.st.db, f.company, Some("2032-02"), None).await.expect("изписване");
    assert_eq!(posted["amount"].as_str(), Some("14.00"));
    let mut lines = writeoff_cents(&f, "2032-02").await;
    lines.sort();
    let mut want = vec![
        ("702".into(), "debit".into(), 800),
        ("304".into(), "credit".into(), 800),
        ("701".into(), "debit".into(), 600),
        ("303".into(), "credit".into(), 600),
    ];
    want.sort();
    assert_eq!(lines, want, "изписването не е по правилата на артикулите");

    let again = stock_writeoff::run(&f.st.db, f.company, Some("2032-02"), None).await.expect("повторно изписване");
    assert_eq!(again["amount"].as_str(), Some("14.00"));
    let entries = invoice_read::qry(
        &f.st.db,
        &format!(
            "SELECT id FROM journal_entries WHERE company_id = {} AND document_type = 'stock_writeoff' AND document_number = {}",
            f.company,
            db::lit("2032-02")
        ),
    )
    .await
    .expect("запис");
    assert_eq!(entries.len(), 1, "повторният пуск удвоява записа");
    let mut again_lines = writeoff_cents(&f, "2032-02").await;
    again_lines.sort();
    assert_eq!(again_lines, want);

    if let Some(id) = extra_b {
        let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM stock_account_rules WHERE id = {id}")).await;
    }
    purge(&f.st).await;
}

async fn create_material(f: &Fixture, code: &str, auto: bool) -> Value {
    let (status, Json(product)) = master::product_create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "name": format!("Тест материал {code}"),
            "code": code,
            "unit": "H87",
            "price": "12.00",
            "cost_price": "5.00",
            "product_type": "10",
            "auto_write_off": auto,
        })),
    )
    .await
    .expect("материалът не се създава");
    assert_eq!(status, axum::http::StatusCode::CREATED);
    assert_eq!(product["product_type"].as_str(), Some("10"));
    assert_eq!(product["inventory_account_id"].as_i64(), Some(account_id(&f.st, f.company, "302").await as i64));
    assert_eq!(product["revenue_account_id"].as_i64(), Some(account_id(&f.st, f.company, "706").await as i64));
    assert_eq!(product["expense_account_id"].as_i64(), Some(account_id(&f.st, f.company, "601").await as i64));
    product
}

/// Материалът има свои 302/706/601. Незначителният се изписва веднага,
/// а основният остава на склад и при продажба отива по себестойност в 601.
#[tokio::test]
async fn fiscal_material_auto_writeoff_and_sale() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };

    let auto = create_material(&f, "TST-MAT-AUTO", true).await;
    let auto_id = auto["id"].as_i64().expect("id на автоматичен материал") as i32;
    let fa = with_product(&f, auto_id);
    let auto_buy = create_invoice(&fa, "T-MAT-AUTO-BUY", "in", "11", "2", "5.00", "10.00", "2.00", "12.00", "2031-01-15").await;
    invoice_post::post_one(&f.st, f.company, auto_buy).await.expect("автоматично изписване при покупка");
    assert_journal(
        &fa,
        auto_buy,
        &[
            ("302", "debit", 1000),
            ("601", "debit", 1000),
            ("4531", "debit", 200),
            ("302", "credit", 1000),
            ("401", "credit", 1200),
        ],
    )
    .await;
    assert_eq!(stock_pair(&fa, auto_id).await, (dec::or0("0"), dec::or0("0")));

    let manual = create_material(&f, "TST-MAT-SELL", false).await;
    let manual_id = manual["id"].as_i64().expect("id на материал за продажба") as i32;
    let rules = stock_rules::load(&f.st.db, f.company).await.expect("складови правила");
    let inv302 = account_id(&f.st, f.company, "302").await;
    let exp601 = account_id(&f.st, f.company, "601").await;
    assert!(stock_rules::material_line_allowed(&f.st.db, f.company, &rules, manual_id, inv302, exp601).await.expect("разходната сметка на артикула"));
    assert!(!stock_rules::material_line_allowed(&f.st.db, f.company, &rules, auto_id, inv302, exp601).await.expect("без повторно изписване"));
    let fm = with_product(&f, manual_id);
    let buy = create_invoice(&fm, "T-MAT-SELL-BUY", "in", "11", "10", "5.00", "50.00", "10.00", "60.00", "2032-03-05").await;
    invoice_post::post_one(&f.st, f.company, buy).await.expect("покупка на материал за продажба");
    assert_eq!(stock_pair(&fm, manual_id).await, (dec::or0("10"), dec::or0("50")));
    let sell = create_invoice(&fm, "T-MAT-SELL-OUT", "out", "01", "2", "12.00", "24.00", "4.80", "28.80", "2032-03-06").await;
    invoice_post::post_one(&f.st, f.company, sell).await.expect("продажба на материал");
    assert_journal(
        &fm,
        sell,
        &[("411", "debit", 2880), ("706", "credit", 2400), ("4532", "credit", 480)],
    )
    .await;
    assert_eq!(stock_pair(&fm, manual_id).await, (dec::or0("8"), dec::or0("40")));

    skip_month(&f.st, "2032-03").await;
    let written = stock_writeoff::run(&f.st.db, f.company, Some("2032-03"), None)
        .await
        .expect("изписване на продадения материал");
    assert_eq!(written["amount"].as_str(), Some("10.00"));
    let mut lines = writeoff_cents(&f, "2032-03").await;
    lines.sort();
    assert_eq!(lines, vec![("302".into(), "credit".into(), 1000), ("601".into(), "debit".into(), 1000)]);

    purge(&f.st).await;
}


/// Марж режим по примера от ръководството: 5800 → 8000 дава ДДС 366.67;
/// износът е основа при 0%; загубата не намалява другите маржове;
/// кредитното известие в следващия месец е корекция, не промяна на стария протокол.
#[tokio::test]
async fn margin_protocol_guide_example() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let a304 = account_id(&f.st, f.company, "304").await;
    // покупка от физическо лице (без данъчен документ)
    let buy = create_invoice(&f, "T-MARG-BUY", "in", "01", "1", "5800.00", "5800.00", "0.00", "5800.00", "2031-01-05").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'purchase_no_doc' WHERE id = {buy}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, buy).await.expect("пост покупка");
    // продажба в България
    let sell = create_invoice(&f, "T-MARG-SELL", "out", "01", "1", "8000.00", "8000.00", "0.00", "8000.00", "2031-01-20").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'sale' WHERE id = {sell}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, sell).await.expect("пост продажба");
    // износ: втори продукт
    let p2 = invoice_read::nid(&f.st.db, "products").await.unwrap();
    invoice_read::exe(&f.st.db, &format!("INSERT INTO products (id, company_id, name, code, description, unit, price, cost_price, vat_rate, is_service, is_inventory, inventory_account_id, revenue_account_id, stock_quantity, stock_value, is_active) VALUES ({p2}, {}, 'Тест Марж Износ', 'T-MARG-EXP', '', 'C62', '0', '0', '20', 0, 1, {a304}, {}, '0', '0', 1)", f.company, account_id(&f.st, f.company, "702").await)).await.unwrap();
    let obuy = create_invoice(&f, "T-MARG-EXP-BUY", "in", "01", "1", "15000.00", "15000.00", "0.00", "15000.00", "2031-01-06").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'purchase_invoice' WHERE id = {obuy}")).await.unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_line_extra SET product_id = {p2} WHERE id = (SELECT id FROM invoice_lines WHERE invoice_id = {obuy} LIMIT 1)")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, obuy).await.expect("пост износ покупка");
    let osell = create_invoice(&f, "T-MARG-EXP-SELL", "out", "01", "1", "19000.00", "19000.00", "0.00", "19000.00", "2031-01-21").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'sale_export' WHERE id = {osell}")).await.unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_line_extra SET product_id = {p2} WHERE id = (SELECT id FROM invoice_lines WHERE invoice_id = {osell} LIMIT 1)")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, osell).await.expect("пост износ продажба");
    // загуба: трети продукт от началните салда
    let p3 = invoice_read::nid(&f.st.db, "products").await.unwrap();
    invoice_read::exe(&f.st.db, &format!("INSERT INTO products (id, company_id, name, code, description, unit, price, cost_price, vat_rate, is_service, is_inventory, inventory_account_id, revenue_account_id, stock_quantity, stock_value, is_active) VALUES ({p3}, {}, 'Тест Марж Загуба', 'T-MARG-LOSS', '', 'C62', '0', '0', '20', 0, 1, {a304}, {}, '0', '0', 1)", f.company, account_id(&f.st, f.company, "702").await)).await.unwrap();
    let oid = invoice_read::nid(&f.st.db, "opening_balances").await.unwrap();
    invoice_read::exe(&f.st.db, &format!("INSERT INTO opening_balances (id, company_id, fiscal_year, account_id, debit, credit, counterpart_id, product_id, quantity, description, margin_price) VALUES ({oid}, {}, 2031, {a304}, '10000.00', '0', 0, {p3}, '1', 'тест марж', '10000.00')", f.company)).await.unwrap();
    let lsell = create_invoice(&f, "T-MARG-LOSS-SELL", "out", "01", "1", "9500.00", "9500.00", "0.00", "9500.00", "2031-01-22").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'sale' WHERE id = {lsell}")).await.unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_line_extra SET product_id = {p3} WHERE id = (SELECT id FROM invoice_lines WHERE invoice_id = {lsell} LIMIT 1)")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, lsell).await.expect("пост загуба");

    let Json(pv) = crate::vat_margin::show(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat_margin::MonthQ { month: Some("2031-01".into()) })).await.expect("преглед");
    assert!(pv["blocks"].as_array().unwrap().is_empty(), "блокове: {}", pv["blocks"]);
    let rows = pv["rows"].as_array().unwrap();
    let bg = rows.iter().find(|r| r["name"].as_str() == Some("Тест Артикул")).expect("bg ред");
    assert_eq!(bg["purchase_price"].as_str(), Some("5800.00"));
    assert_eq!(bg["margin"].as_str(), Some("2200.00"));
    assert_eq!(bg["base"].as_str(), Some("1833.33"));
    assert_eq!(bg["vat"].as_str(), Some("366.67"));
    let exp = rows.iter().find(|r| r["name"].as_str() == Some("Тест Марж Износ")).expect("износ ред");
    assert_eq!(exp["base"].as_str(), Some("4000.00"));
    assert_eq!(exp["vat"].as_str(), Some("0.00"));
    let loss = rows.iter().find(|r| r["name"].as_str() == Some("Тест Марж Загуба")).expect("загуба ред");
    assert_eq!(loss["margin"].as_str(), Some("-500.00"));
    assert_eq!(loss["vat"].as_str(), Some("0.00"));
    assert_eq!(loss["purchase_source"].as_str(), Some("начално салдо"));

    let Json(created) = crate::vat_margin::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-01"}))).await.expect("протокол");
    assert_eq!(created["created"].as_array().unwrap().len(), 1);
    // номерът идва от номерацията на протоколите (09), отделна от фактурите
    let p1 = invoice_read::qry(&f.st.db, &format!("SELECT data FROM margin_protocols WHERE company_id = {} AND month = '2031-01'", f.company)).await.unwrap();
    let d1: Value = serde_json::from_str(&db::cell_str(&p1[0], 0)).expect("data");
    let n1 = d1["number"].as_str().expect("номер").to_string();
    assert!(!n1.is_empty() && n1.chars().all(|c| c.is_ascii_digit()), "номер от серията на протоколите: {n1}");
    // контировка Дт 702 / Кт 4532 за 366.67
    let entries = invoice_read::qry(&f.st.db, &format!("SELECT id FROM journal_entries WHERE company_id = {} AND document_type = 'margin_protocol'", f.company)).await.unwrap();
    assert_eq!(entries.len(), 1);
    let eid = db::cell_i32(&entries[0]);
    let jl = invoice_read::qry(&f.st.db, &format!("SELECT account_number, direction, amount FROM journal_lines WHERE entry_id = {eid} ORDER BY id")).await.unwrap();
    assert_eq!(jl.len(), 2);
    assert_eq!(db::cell_str(&jl[0], 0), "702");
    assert_eq!(db::cell_str(&jl[0], 1), "debit");
    assert_eq!(db::cell_str(&jl[0], 2), "366.67");
    assert_eq!(db::cell_str(&jl[1], 0), "4532");
    assert_eq!(db::cell_str(&jl[1], 2), "366.67");
    // дневник продажби: протоколът в 11/21 и износът в 14; фактурите без стойности
    let Json(reg) = crate::vat::registers(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat::PeriodQ { period: Some("2031-01".into()), kind: None })).await.expect("дневници");
    let cells = &reg["cells"];
    assert_eq!(cells["01-11"].as_str(), Some("1833.33"));
    assert_eq!(cells["01-21"].as_str(), Some("366.67"));
    assert_eq!(cells["01-14"].as_str(), Some("4000.00"));
    let sales = reg["sales"].as_array().unwrap();
    let proto = sales.iter().find(|l| l["document_type"].as_str() == Some("09")).expect("протокол ред");
    assert_eq!(proto["base_20"].as_str(), Some("1833.33"));
    assert_eq!(proto["vat_20"].as_str(), Some("366.67"));
    assert_eq!(proto["base_0"].as_str(), Some("4000.00"));
    let sinv = sales.iter().find(|l| l["document_number"].as_str() == Some("T-MARG-SELL")).expect("продажба ред");
    assert_eq!(sinv["total_base"].as_str(), Some("0.00"));
    assert_eq!(sinv["total_vat"].as_str(), Some("0.00"));
    // покупката без документ не влиза в дневника за покупки
    let purch = reg["purchases"].as_array().unwrap();
    assert!(purch.iter().all(|l| l["document_number"].as_str() != Some("T-MARG-BUY")));
    assert!(purch.iter().any(|l| l["document_number"].as_str() == Some("T-MARG-EXP-BUY")));

    // кредитно известие през февруари → корекция, старият протокол не се пипа
    let (cc, Json(cv)) = invoices::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "direction": "out",
            "document_type": "03",
            "number": "T-MARG-CN",
            "issue_date": "2031-02-10",
            "due_date": "2031-02-10",
            "accounting_month": "2031-02",
            "counterpart_id": f.counterpart,
            "original_invoice_id": sell,
            "margin_kind": "sale",
            "lines": [{
                "product_id": f.product,
                "quantity": "0",
                "unit_price": "1000.00",
                "vat_rate": "0",
                "net_amount": "1000.00",
                "vat_amount": "0.00",
                "total_amount": "1000.00",
            }],
        })),
    )
    .await
    .expect("известие");
    assert_eq!(cc, axum::http::StatusCode::CREATED);
    let cn = cv["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, cn).await.expect("пост известие");
    let Json(pv2) = crate::vat_margin::show(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat_margin::MonthQ { month: Some("2031-02".into()) })).await.expect("преглед 02");
    let bg2 = pv2["rows"].as_array().unwrap().iter().find(|r| r["name"].as_str() == Some("Тест Артикул")).expect("ред 02");
    assert_eq!(bg2["corrections_vat"].as_str(), Some("-166.67"));
    assert_eq!(bg2["corrections_base"].as_str(), Some("-833.33"));
    let Json(c2) = crate::vat_margin::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-02"}))).await.expect("корекции");
    assert_eq!(c2["created"].as_array().unwrap().len(), 1);
    let e2 = invoice_read::qry(&f.st.db, &format!("SELECT journal_entry_id, data FROM margin_protocols WHERE company_id = {} AND month = '2031-02' AND kind = 'corrections'", f.company)).await.unwrap();
    assert_eq!(e2.len(), 1);
    let d2: Value = serde_json::from_str(&db::cell_str(&e2[0], 1)).expect("data корекции");
    let n2 = d2["number"].as_str().expect("номер корекции").to_string();
    assert!(n2.chars().all(|c| c.is_ascii_digit()) && n2.parse::<i64>().unwrap() > n1.parse::<i64>().unwrap(), "номерацията на протоколите расте: {n1} → {n2}");
    let eid2 = db::cell_i32_at(&e2[0], 0);
    let jn = invoice_read::qry(&f.st.db, &format!("SELECT document_number FROM journal_entries WHERE id = {eid2}")).await.unwrap();
    assert_eq!(db::cell_str(&jn[0], 0), n2);
    let jl2 = invoice_read::qry(&f.st.db, &format!("SELECT account_number, direction, amount FROM journal_lines WHERE entry_id = {eid2} ORDER BY id")).await.unwrap();
    assert_eq!(db::cell_str(&jl2[0], 0), "4532");
    assert_eq!(db::cell_str(&jl2[0], 1), "debit");
    assert_eq!(db::cell_str(&jl2[0], 2), "166.67");
    // старият протокол остава непроменен
    let old = invoice_read::qry(&f.st.db, &format!("SELECT total_vat FROM margin_protocols WHERE company_id = {} AND month = '2031-01'", f.company)).await.unwrap();
    assert_eq!(db::cell_str(&old[0], 0), "366.67");
    purge(&f.st).await;
}

/// Липсваща покупна цена блокира протокола („всичко или нищо“).
#[tokio::test]
async fn margin_blocks_missing_purchase() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let sell = create_invoice(&f, "T-MARG-SELL", "out", "01", "1", "8000.00", "8000.00", "0.00", "8000.00", "2031-03-20").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'sale' WHERE id = {sell}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, sell).await.expect("пост");
    let Json(pv) = crate::vat_margin::show(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat_margin::MonthQ { month: Some("2031-03".into()) })).await.expect("преглед");
    assert!(!pv["blocks"].as_array().unwrap().is_empty());
    let err = crate::vat_margin::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-03"}))).await.expect_err("блок");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    purge(&f.st).await;
}

/// Генерираните PDF-и се прикачат към контировката на протокола и не се
/// пипат ръчно; изтриването на протокола ги маха и от диска.
#[tokio::test]
async fn margin_protocol_pdf_attachments() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let buy = create_invoice(&f, "T-MARG-BUY", "in", "01", "1", "5800.00", "5800.00", "0.00", "5800.00", "2031-04-05").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'purchase_no_doc' WHERE id = {buy}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, buy).await.expect("пост покупка");
    let sell = create_invoice(&f, "T-MARG-SELL", "out", "01", "1", "8000.00", "8000.00", "0.00", "8000.00", "2031-04-20").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'sale' WHERE id = {sell}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, sell).await.expect("пост продажба");
    crate::vat_margin::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-04"}))).await.expect("протокол");
    let entries = invoice_read::qry(&f.st.db, &format!("SELECT id FROM journal_entries WHERE company_id = {} AND document_type = 'margin_protocol'", f.company)).await.unwrap();
    assert_eq!(entries.len(), 1);
    let eid = db::cell_i32(&entries[0]);
    let Json(files) = crate::journal_files::list(State(f.st.clone()), f.headers.clone(), axum::extract::Path(eid)).await.expect("прикачени");
    let items = files["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "протокол + отчет: {files}");
    let names: Vec<&str> = items.iter().filter_map(|i| i["name"].as_str()).collect();
    assert!(names.contains(&"protokol-chl90-2031-04-deliveries.pdf"), "{names:?}");
    assert!(names.contains(&"otchet-chl120-2031-04.pdf"), "{names:?}");
    let fid = items[0]["id"].as_i64().expect("id") as i32;
    let res = crate::journal_files::download(State(f.st.clone()), f.headers.clone(), axum::extract::Path((eid, fid))).await.expect("сваляне");
    assert_eq!(res.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(res.into_body(), 10 * 1024 * 1024).await.expect("тяло");
    assert!(bytes.starts_with(b"%PDF"), "PDF съдържание");
    let paths = invoice_read::qry(&f.st.db, &format!("SELECT path FROM journal_files WHERE entry_id = {eid}")).await.unwrap();
    let err = crate::journal_files::upload(State(f.st.clone()), f.headers.clone(), axum::extract::Path(eid), Json(json!({"name": "ръчен.pdf", "data": "eA=="}))).await.expect_err("ръчно качване");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let err = crate::journal_files::delete(State(f.st.clone()), f.headers.clone(), axum::extract::Path((eid, fid))).await.expect_err("ръчно триене");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    crate::vat_margin::delete(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat_margin::MonthQ { month: Some("2031-04".into()) })).await.expect("изтриване");
    let left = invoice_read::qry(&f.st.db, &format!("SELECT id FROM journal_files WHERE entry_id = {eid}")).await.unwrap();
    assert!(left.is_empty());
    for r in &paths {
        assert!(!std::path::Path::new(&db::cell_str(r, 0)).exists(), "файлът остава на диска");
    }
    purge(&f.st).await;
}

/// Редът по ръководството: първо протоколите по чл.117, после маржът.
#[tokio::test]
async fn margin_requires_art117_protocols_first() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let (code, Json(v)) = invoices::create(
        State(f.st.clone()),
        f.headers.clone(),
        Json(json!({
            "direction": "in",
            "document_type": "01",
            "number": "T-MARG-117",
            "issue_date": "2031-05-04",
            "due_date": "2031-05-04",
            "accounting_month": "2031-05",
            "counterpart_id": f.counterpart,
            "exclude_vat": 1,
            "lines": [{
                "product_id": f.product,
                "quantity": "1",
                "unit_price": "1000.00",
                "vat_rate": "0",
                "net_amount": "1000.00",
                "vat_amount": "0.00",
                "total_amount": "1000.00",
            }],
        })),
    )
    .await
    .expect("ВОП фактура");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    let src = v["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, src).await.expect("пост ВОП");
    let buy = create_invoice(&f, "T-MARG-BUY", "in", "01", "1", "5800.00", "5800.00", "0.00", "5800.00", "2031-05-05").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'purchase_no_doc' WHERE id = {buy}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, buy).await.expect("пост покупка");
    let sell = create_invoice(&f, "T-MARG-SELL", "out", "01", "1", "8000.00", "8000.00", "0.00", "8000.00", "2031-05-20").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'sale' WHERE id = {sell}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, sell).await.expect("пост продажба");
    let Json(pv) = crate::vat_margin::show(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat_margin::MonthQ { month: Some("2031-05".into()) })).await.expect("преглед");
    assert_eq!(pv["unissued_117"].as_i64(), Some(1));
    let Json(st) = crate::closing::steps(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::closing::MonthQ { year: Some("2031".into()), month: Some("5".into()) })).await.expect("стъпки");
    assert_eq!(st["unissued_117"].as_i64(), Some(1));
    let s1 = st["steps"].as_array().unwrap().iter().find(|s| s["key"].as_str() == Some("protocols117")).expect("стъпка 1");
    assert_eq!(s1["status"].as_str(), Some("pending"));
    let err = crate::vat_margin::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-05"}))).await.expect_err("блок");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let detail = err.1 .0["detail"].as_str().unwrap_or("");
    assert!(detail.contains("чл.117"), "{detail}");
    let (pc, Json(p)) = crate::invoice_special::issue_protocol(State(f.st.clone()), f.headers.clone(), axum::extract::Path(src), Some(Json(json!({"number": "T-MARG-117-P"})))).await.expect("протокол чл.117");
    assert_eq!(pc, axum::http::StatusCode::CREATED);
    let pid = p["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, pid).await.expect("пост протокол");
    let Json(pv2) = crate::vat_margin::show(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat_margin::MonthQ { month: Some("2031-05".into()) })).await.expect("преглед 2");
    assert_eq!(pv2["unissued_117"].as_i64(), Some(0));
    let Json(c) = crate::vat_margin::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-05"}))).await.expect("марж след чл.117");
    assert_eq!(c["created"].as_array().unwrap().len(), 1);
    purge(&f.st).await;
}

/// Месец само със загуби: протокол не се създава и месецът се приключва.
#[tokio::test]
async fn margin_loss_only_month_closes() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let oss_original = oss_reset(&f).await;
    let buy = create_invoice(&f, "T-MARG-BUY", "in", "01", "1", "10000.00", "10000.00", "0.00", "10000.00", "2031-06-05").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'purchase_no_doc' WHERE id = {buy}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, buy).await.expect("пост покупка");
    let sell = create_invoice(&f, "T-MARG-SELL", "out", "01", "1", "9500.00", "9500.00", "0.00", "9500.00", "2031-06-20").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'sale' WHERE id = {sell}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, sell).await.expect("пост продажба");
    let Json(c) = crate::vat_margin::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-06"}))).await.expect("без протокол");
    assert!(c["created"].as_array().unwrap().is_empty());
    assert!(c["protocols"].as_array().unwrap().is_empty());
    let Json(cl) = crate::periods::close(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "month": 6}))).await.expect("приключване без протокол");
    let jun = cl["items"].as_array().unwrap().iter().find(|i| i["month"].as_i64() == Some(6)).expect("юни");
    assert_eq!(jun["status"].as_str(), Some("closed"));
    crate::periods::reopen(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "month": 6}))).await.expect("отваряне");
    oss_restore(&f, &oss_original).await;
    purge(&f.st).await;
}

/// Износ с положителен марж: протокол без контировъчни редове, но с ред в
/// дневника за продажбите (колона 21 / клетка 14).
#[tokio::test]
async fn margin_export_only_declares_without_posting() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let buy = create_invoice(&f, "T-MARG-BUY", "in", "01", "1", "15000.00", "15000.00", "0.00", "15000.00", "2031-07-06").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'purchase_invoice' WHERE id = {buy}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, buy).await.expect("пост покупка");
    let sell = create_invoice(&f, "T-MARG-SELL", "out", "01", "1", "19000.00", "19000.00", "0.00", "19000.00", "2031-07-21").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'sale_export' WHERE id = {sell}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, sell).await.expect("пост износ");
    let Json(c) = crate::vat_margin::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-07"}))).await.expect("протокол");
    assert_eq!(c["created"].as_array().unwrap().len(), 1);
    let eid = c["protocols"][0]["journal_entry_id"].as_i64().expect("документ") as i32;
    assert!(eid > 0, "износът иска документ без редове");
    let lines = invoice_read::qry(&f.st.db, &format!("SELECT id FROM journal_lines WHERE entry_id = {eid}")).await.unwrap();
    assert!(lines.is_empty(), "няма ДДС за начисляване");
    let Json(reg) = crate::vat::registers(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat::PeriodQ { period: Some("2031-07".into()), kind: None })).await.expect("дневници");
    assert_eq!(reg["cells"]["01-14"].as_str(), Some("4000.00"));
    assert_eq!(reg["cells"]["01-11"].as_str(), Some("0.00"));
    let proto = reg["sales"].as_array().unwrap().iter().find(|l| l["document_type"].as_str() == Some("09")).expect("ред 09");
    assert_eq!(proto["base_0"].as_str(), Some("4000.00"));
    assert_eq!(proto["vat_20"].as_str(), Some("0.00"));
    purge(&f.st).await;
}

/// OSS тестовете започват от изключен режим и чистят следи от предишни прогони.
async fn oss_reset(f: &Fixture) -> String {
    let rows = invoice_read::qry(&f.st.db, &format!("SELECT settings FROM companies WHERE id = {}", f.company)).await.unwrap();
    let original = db::cell_str(&rows[0], 0);
    let mut obj: Value = serde_json::from_str(&original).unwrap_or(json!({}));
    obj["oss_enabled"] = json!(false);
    let _ = crate::companies::update(State(f.st.clone()), f.headers.clone(), axum::extract::Path(f.company), Json(json!({"settings": obj.to_string()}))).await;
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM accounts WHERE company_id = {} AND number = '4534'", f.company)).await;
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM counterparts WHERE company_id = {} AND name = 'Население'", f.company)).await;
    original
}

async fn oss_restore(f: &Fixture, original: &str) {
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM accounts WHERE company_id = {} AND number = '4534'", f.company)).await;
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM counterparts WHERE company_id = {} AND name = 'Население'", f.company)).await;
    let _ = invoice_read::exe(&f.st.db, &format!("UPDATE companies SET settings = {} WHERE id = {}", db::lit(original), f.company)).await;
}

async fn oss_on(f: &Fixture) {
    let rows = invoice_read::qry(&f.st.db, &format!("SELECT settings FROM companies WHERE id = {}", f.company)).await.unwrap();
    let mut obj: Value = serde_json::from_str(&db::cell_str(&rows[0], 0)).unwrap_or(json!({}));
    obj["oss_enabled"] = json!(true);
    crate::companies::update(State(f.st.clone()), f.headers.clone(), axum::extract::Path(f.company), Json(json!({"settings": obj.to_string()}))).await.expect("включване");
}

/// OSS режимът се включва от настройките и създава сметка 4534 и „Население“.
#[tokio::test]
async fn oss_enable_creates_account_and_population() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    let Json(before) = crate::oss::status(State(f.st.clone()), f.headers.clone()).await.expect("статус");
    assert_eq!(before["enabled"].as_bool(), Some(false));
    assert_eq!(before["missing"].as_array().unwrap().len(), 2);
    oss_on(&f).await;
    let Json(on) = crate::oss::status(State(f.st.clone()), f.headers.clone()).await.expect("статус 2");
    assert_eq!(on["enabled"].as_bool(), Some(true));
    let aid = on["account_id"].as_i64().expect("сметка") as i32;
    let cid = on["counterpart_id"].as_i64().expect("контрагент") as i32;
    assert!(aid > 0 && cid > 0);
    assert!(on["missing"].as_array().unwrap().is_empty(), "{}", on["missing"]);
    let acc = invoice_read::qry(&f.st.db, &format!("SELECT number, name FROM accounts WHERE id = {aid}")).await.unwrap();
    assert_eq!(db::cell_str(&acc[0], 0), "4534");
    assert_eq!(db::cell_str(&acc[0], 1), "ДДС по OSS режим");
    let cp = invoice_read::qry(&f.st.db, &format!("SELECT name FROM counterparts WHERE id = {cid}")).await.unwrap();
    assert_eq!(db::cell_str(&cp[0], 0), "Население");
    let mut obj: Value = serde_json::from_str(&original).unwrap_or(json!({}));
    obj["oss_enabled"] = json!(false);
    crate::companies::update(State(f.st.clone()), f.headers.clone(), axum::extract::Path(f.company), Json(json!({"settings": obj.to_string()}))).await.expect("изключване");
    let Json(off) = crate::oss::status(State(f.st.clone()), f.headers.clone()).await.expect("статус 3");
    assert_eq!(off["enabled"].as_bool(), Some(false));
    assert_eq!(off["account_id"].as_i64(), Some(aid as i64), "изключването не трие сметката");
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// OSS отчет по примера от ръководството: DE 119 EUR (19%) и PL 246 PLN
/// (23%, курс 0.235) → Дт 411 176.81 / Кт 702 147.00 / Кт 4534 29.81.
#[tokio::test]
async fn oss_report_guide_example() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    oss_on(&f).await;
    let rid = invoice_read::nid(&f.st.db, "exchange_rates").await.unwrap();
    invoice_read::exe(&f.st.db, &format!("INSERT INTO exchange_rates (id, currency_code, rate, rate_date, created_at) VALUES ({rid}, 'PLN', '4.255319', '2031-10-01', '')")).await.unwrap();
    let body = json!({
        "report_date": "2031-10-15",
        "lines": [
            {"account_number": "702", "country": "DE", "supply_kind": "goods", "rate_kind": "standard", "rate": "19", "gross": "119.00", "currency": "EUR"},
            {"account_number": "702", "country": "PL", "supply_kind": "goods", "rate_kind": "standard", "rate": "23", "gross": "246.00", "currency": "PLN", "fx_rate": "0.235"},
        ],
    });
    let (code, Json(rep)) = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(body)).await.expect("чернова");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    let id = rep["id"].as_i64().expect("id") as i32;
    assert_eq!(rep["status"].as_str(), Some("draft"));
    assert_eq!(rep["number"].as_str(), Some("OSS-15.10.2031"));
    assert_eq!(rep["vat_period"].as_str(), Some("2031-10"));
    let Json(pv) = crate::oss_reports::preview(State(f.st.clone()), f.headers.clone(), axum::extract::Path(id)).await.expect("преглед");
    assert!(pv["errors"].as_array().unwrap().is_empty(), "{}", pv["errors"]);
    let s = &pv["summary"];
    assert_eq!(s["total_base"].as_str(), Some("147.00"));
    assert_eq!(s["total_vat"].as_str(), Some("29.81"));
    assert_eq!(s["total_gross"].as_str(), Some("176.81"));
    let pl = s["currencies"].as_array().unwrap().iter().find(|c| c["currency"].as_str() == Some("PLN")).expect("PLN");
    assert_eq!(pl["base"].as_str(), Some("200.00"));
    assert_eq!(pl["vat"].as_str(), Some("46.00"));
    let Json(done) = crate::oss_reports::confirm(State(f.st.clone()), f.headers.clone(), axum::extract::Path(id)).await.expect("създаване");
    assert_eq!(done["status"].as_str(), Some("created"));
    let eid = done["journal_entry_id"].as_i64().expect("контировка") as i32;
    let jl = invoice_read::qry(&f.st.db, &format!("SELECT account_number, direction, amount FROM journal_lines WHERE entry_id = {eid} ORDER BY id")).await.unwrap();
    let got: Vec<(String, String, String)> = jl.iter().map(|r| (db::cell_str(r, 0), db::cell_str(r, 1), db::cell_str(r, 2))).collect();
    assert_eq!(got, vec![
        ("411".to_string(), "debit".to_string(), "176.81".to_string()),
        ("702".to_string(), "credit".to_string(), "147.00".to_string()),
        ("4534".to_string(), "credit".to_string(), "29.81".to_string()),
    ]);
    let (_, Json(rep2)) = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({"report_date": "2031-10-15", "lines": [{"country": "DE", "gross": "119.00", "rate": "19"}]}))).await.expect("втора чернова");
    let id2 = rep2["id"].as_i64().expect("id2") as i32;
    assert_eq!(rep2["number"].as_str(), Some("OSS-15.10.2031/2"));
    crate::oss_reports::confirm(State(f.st.clone()), f.headers.clone(), axum::extract::Path(id2)).await.expect("втори отчет");
    let (cc, Json(cp)) = crate::oss_reports::copy(State(f.st.clone()), f.headers.clone(), axum::extract::Path(id)).await.expect("копие");
    assert_eq!(cc, axum::http::StatusCode::CREATED);
    assert_eq!(cp["status"].as_str(), Some("draft"));
    let id3 = cp["id"].as_i64().expect("id3") as i32;
    let res = crate::oss_reports::print(State(f.st.clone()), f.headers.clone(), axum::extract::Path(id), axum::extract::Query(crate::oss_reports::FormatQ { format: Some("pdf".into()) })).await.expect("печат");
    let bytes = axum::body::to_bytes(res.into_body(), 10 * 1024 * 1024).await.unwrap();
    assert!(bytes.starts_with(b"%PDF"));
    assert_eq!(crate::oss_reports::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(id)).await.unwrap(), axum::http::StatusCode::NO_CONTENT);
    let left = invoice_read::qry(&f.st.db, &format!("SELECT id FROM journal_entries WHERE document_type = 'oss_report' AND document_id = {id}")).await.unwrap();
    assert!(left.is_empty());
    for rid2 in [id2, id3] {
        let _ = crate::oss_reports::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(rid2)).await;
    }
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM exchange_rates WHERE id = {rid}")).await;
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// Прегледът е „всичко или нищо“: грешните редове спират създаването.
#[tokio::test]
async fn oss_report_validation_blocks() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    let err = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({"report_date": "2031-10-15", "lines": [{"country": "DE", "gross": "119.00"}]}))).await.expect_err("изключен режим");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    oss_on(&f).await;
    let (_, Json(rep)) = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "report_date": "2031-10-15",
        "lines": [
            {"account_number": "999", "country": "DE", "gross": "119.00", "rate": "19"},
            {"country": "ZZ", "gross": "10.00", "rate": "19"},
            {"country": "XI", "supply_kind": "services", "gross": "10.00", "rate": "20", "fx_rate": "1.17"},
        ],
    }))).await.expect("чернова");
    let id = rep["id"].as_i64().expect("id") as i32;
    let Json(pv) = crate::oss_reports::preview(State(f.st.clone()), f.headers.clone(), axum::extract::Path(id)).await.expect("преглед");
    let msgs: Vec<&str> = pv["errors"].as_array().unwrap().iter().filter_map(|e| e["message"].as_str()).collect();
    assert_eq!(msgs.len(), 3, "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("сметката трябва да е")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("непозната държава")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("Северна Ирландия")), "{msgs:?}");
    let err = crate::oss_reports::confirm(State(f.st.clone()), f.headers.clone(), axum::extract::Path(id)).await.expect_err("блок");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let _ = crate::oss_reports::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(id)).await;
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// OSS деклариране: вид 81 без контировка, колона 23 → клетка 18, заключване
/// на отчетите за месеца и чакане на приключването.
#[tokio::test]
async fn oss_declaration_register_and_lock() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    oss_on(&f).await;
    let (_, Json(rep)) = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "report_date": "2031-10-15",
        "lines": [{"account_number": "702", "country": "DE", "gross": "119.00", "rate": "19", "currency": "EUR"}],
    }))).await.expect("чернова");
    let rid = rep["id"].as_i64().expect("id") as i32;
    crate::oss_reports::confirm(State(f.st.clone()), f.headers.clone(), axum::extract::Path(rid)).await.expect("отчет");
    let Json(before) = crate::oss_decl::index(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_decl::MonthQ { month: Some("2031-10".into()) })).await.expect("състояние");
    assert_eq!(before["expected_base"].as_str(), Some("100.00"));
    assert!(before["declaration"].is_null());
    assert_eq!(before["matches"].as_bool(), Some(false));
    let err = crate::periods::close(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "month": 10}))).await.expect_err("недекларирано");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let Json(decl) = crate::oss_decl::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-10"}))).await.expect("деклариране");
    assert_eq!(decl["matches"].as_bool(), Some(true));
    assert_eq!(decl["declared_base"].as_str(), Some("100.00"));
    let d = &decl["declaration"];
    let number = d["number"].as_str().expect("номер").to_string();
    assert!(!number.is_empty() && number.chars().all(|c| c.is_ascii_digit()), "номер от серията: {number}");
    let eid = d["journal_entry_id"].as_i64().expect("документ") as i32;
    let jl = invoice_read::qry(&f.st.db, &format!("SELECT id FROM journal_lines WHERE entry_id = {eid}")).await.unwrap();
    assert!(jl.is_empty(), "декларирането е без счетоводна статия");
    let Json(reg) = crate::vat::registers(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat::PeriodQ { period: Some("2031-10".into()), kind: None })).await.expect("дневници");
    assert_eq!(reg["cells"]["01-23"].as_str(), Some("100.00"));
    assert_eq!(reg["cells"]["01-18"].as_str(), Some("100.00"));
    assert_eq!(reg["cells"]["01-11"].as_str(), Some("0.00"));
    assert_eq!(reg["cells"]["01-20"].as_str(), Some("0.00"));
    let row = reg["sales"].as_array().unwrap().iter().find(|l| l["document_type"].as_str() == Some("81")).expect("ред 81");
    assert_eq!(row["base_oss"].as_str(), Some("100.00"));
    assert_eq!(row["counterpart_name"].as_str(), Some("Население"));
    // заключване: отчетите за месеца не се пипат
    let err = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({"report_date": "2031-10-20", "lines": [{"country": "DE", "gross": "119.00", "rate": "19"}]}))).await.expect_err("заключен месец");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let err = crate::oss_reports::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(rid)).await.expect_err("заключен отчет");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // приключването минава, след като е декларирано и съвпада
    crate::periods::close(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "month": 10}))).await.expect("приключване");
    crate::periods::reopen(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "month": 10}))).await.expect("отваряне");
    // изтриването на декларирането отключва отчетите
    let Json(after) = crate::oss_decl::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_decl::MonthQ { month: Some("2031-10".into()) })).await.expect("изтриване");
    assert!(after["declaration"].is_null());
    let left = invoice_read::qry(&f.st.db, &format!("SELECT id FROM journal_entries WHERE id = {eid}")).await.unwrap();
    assert!(left.is_empty());
    let (_, Json(rep2)) = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({"report_date": "2031-10-20", "lines": [{"country": "DE", "gross": "119.00", "rate": "19"}]}))).await.expect("отключен месец");
    let rid2 = rep2["id"].as_i64().expect("id2") as i32;
    let _ = crate::oss_reports::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(rid2)).await;
    let _ = crate::oss_reports::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(rid)).await;
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// OSS фактура: ДДС по 4534, не влиза отделно в дневника, а се декларира с 81.
/// Кредитното известие е с минус и коригира тримесечието.
#[tokio::test]
async fn oss_invoice_posts_and_declares() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    oss_on(&f).await;
    let sell_body = json!({
        "direction": "out", "document_type": "01", "number": "T-OSS-SELL",
        "issue_date": "2031-11-10", "due_date": "2031-11-10", "accounting_month": "2031-11",
        "counterpart_id": f.counterpart,
        "oss_country": "DE", "oss_supply_kind": "goods", "oss_rate_kind": "standard",
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "100.00", "vat_rate": "19", "net_amount": "100.00", "vat_amount": "19.00", "total_amount": "119.00"}],
    });
    let (code, Json(sv)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(sell_body)).await.expect("OSS фактура");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    let sid = sv["id"].as_i64().expect("id") as i32;
    assert_eq!(sv["oss_country"].as_str(), Some("DE"));
    invoice_post::post_one(&f.st, f.company, sid).await.expect("пост");
    let jl = journal_cents(&f, sid).await;
    assert!(jl.contains(&("411".to_string(), "debit".to_string(), 11900)), "{jl:?}");
    assert!(jl.contains(&("4534".to_string(), "credit".to_string(), 1900)), "{jl:?}");
    assert!(!jl.iter().any(|(n, _, _)| n == "4532"), "чуждото ДДС не е по 4532: {jl:?}");
    let Json(reg) = crate::vat::registers(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat::PeriodQ { period: Some("2031-11".into()), kind: None })).await.expect("дневници");
    assert!(reg["sales"].as_array().unwrap().iter().all(|l| l["document_number"].as_str() != Some("T-OSS-SELL")), "фактурата не влиза отделно");
    assert_eq!(reg["cells"]["01-11"].as_str(), Some("0.00"));
    let Json(d0) = crate::oss_decl::index(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_decl::MonthQ { month: Some("2031-11".into()) })).await.expect("състояние");
    assert_eq!(d0["expected_base"].as_str(), Some("100.00"));
    crate::oss_decl::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-11"}))).await.expect("деклариране");
    let Json(reg2) = crate::vat::registers(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat::PeriodQ { period: Some("2031-11".into()), kind: None })).await.expect("дневници 2");
    assert_eq!(reg2["cells"]["01-23"].as_str(), Some("100.00"));
    assert_eq!(reg2["cells"]["01-18"].as_str(), Some("100.00"));
    // кредитното известие се въвежда с плюс, но се записва с минус (сторно)
    let bad = json!({
        "direction": "out", "document_type": "03", "number": "T-OSS-CN",
        "issue_date": "2031-12-05", "due_date": "2031-12-05", "accounting_month": "2031-12",
        "counterpart_id": f.counterpart, "original_invoice_id": sid,
        "oss_country": "DE", "oss_quarter": "2031-Q4",
        "lines": [{"product_id": f.product, "quantity": "0", "unit_price": "50.00", "vat_rate": "19", "net_amount": "50.00", "vat_amount": "9.50", "total_amount": "59.50"}],
    });
    let (cc, Json(cv)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(bad)).await.expect("кредитно");
    assert_eq!(cc, axum::http::StatusCode::CREATED);
    assert_eq!(cv["lines"][0]["net_amount"].as_str(), Some("-50.00"), "червено сторно");
    let cid = cv["id"].as_i64().expect("id") as i32;
    assert_eq!(cv["oss_quarter"].as_str(), Some("2031-Q4"));
    invoice_post::post_one(&f.st, f.company, cid).await.expect("пост известие");
    let Json(d1) = crate::oss_decl::index(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_decl::MonthQ { month: Some("2031-11".into()) })).await.expect("състояние 2");
    assert_eq!(d1["expected_base"].as_str(), Some("100.00"), "известието е в своя месец");
    let Json(d2) = crate::oss_decl::index(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_decl::MonthQ { month: Some("2031-12".into()) })).await.expect("състояние 3");
    assert_eq!(d2["expected_base"].as_str(), Some("-50.00"));
    let _ = crate::oss_decl::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_decl::MonthQ { month: Some("2031-11".into()) })).await;
    let _ = invoice_post::unpost_one(&f.st, f.company, cid).await;
    let _ = invoice_post::unpost_one(&f.st, f.company, sid).await;
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// Тримесечната OSS справка по примера: DE 100/19, PL 200 PLN × 0.234 = 46.80/10.76,
/// AT 50/10 → част 5 = 39.76. Замразяване, stale, подаване и заключване на месеца.
#[tokio::test]
async fn oss_quarterly_return_guide_example() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    oss_on(&f).await;
    let rid = invoice_read::nid(&f.st.db, "exchange_rates").await.unwrap();
    invoice_read::exe(&f.st.db, &format!("INSERT INTO exchange_rates (id, currency_code, rate, rate_date, created_at) VALUES ({rid}, 'PLN', '4.255319', '2031-10-01', '')")).await.unwrap();
    let rid2 = invoice_read::nid(&f.st.db, "exchange_rates").await.unwrap();
    invoice_read::exe(&f.st.db, &format!("INSERT INTO exchange_rates (id, currency_code, rate, rate_date, created_at) VALUES ({rid2}, 'PLN', '4.273504', '2031-12-31', '')")).await.unwrap();
    let (_, Json(rep)) = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "report_date": "2031-10-15",
        "lines": [
            {"account_number": "702", "country": "DE", "gross": "119.00", "rate": "19", "currency": "EUR"},
            {"account_number": "702", "country": "PL", "gross": "246.00", "rate": "23", "currency": "PLN", "fx_rate": "0.235"},
        ],
    }))).await.expect("чернова");
    let oid = rep["id"].as_i64().expect("id") as i32;
    crate::oss_reports::confirm(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid)).await.expect("отчет");
    let (code, Json(av)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "direction": "out", "document_type": "01", "number": "T-OSS-AT",
        "issue_date": "2031-10-20", "due_date": "2031-10-20", "accounting_month": "2031-10",
        "counterpart_id": f.counterpart, "oss_country": "AT", "oss_supply_kind": "goods", "oss_rate_kind": "standard",
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "50.00", "vat_rate": "20", "net_amount": "50.00", "vat_amount": "10.00", "total_amount": "60.00"}],
    }))).await.expect("OSS фактура");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    let aid = av["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, aid).await.expect("пост");
    let q = crate::oss_return::QuarterQ { year: Some("2031".into()), quarter: Some("4".into()) };
    let Json(st0) = crate::oss_return::index(State(f.st.clone()), f.headers.clone(), axum::extract::Query(q)).await.expect("състояние");
    assert!(st0["saved"].is_null());
    let cur = &st0["current"];
    assert_eq!(cur["total_payable"].as_str(), Some("39.76"), "справка: {cur}");
    let pl = cur["part2b"].as_array().unwrap().iter().find(|r| r["country"].as_str() == Some("PL")).expect("PL ред");
    assert_eq!(pl["base_eur"].as_str(), Some("46.80"));
    assert_eq!(pl["vat_eur"].as_str(), Some("10.76"));
    assert_eq!(pl["rate_date"].as_str(), Some("2031-12-31"));
    assert_eq!(cur["part2a"].as_array().unwrap().len(), 0);
    assert_eq!(cur["part3"].as_array().unwrap().len(), 0);
    // без изготвена справка месецът не се заключва
    let err = crate::periods::close(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "month": 12}))).await.expect_err("без справка");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let Json(prep) = crate::oss_return::prepare(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "quarter": 4}))).await.expect("изготвяне");
    assert_eq!(prep["saved"]["status"].as_str(), Some("final"));
    assert_eq!(prep["stale"].as_bool(), Some(false));
    assert_eq!(prep["saved"]["total_payable"].as_str(), Some("39.76"));
    crate::periods::close(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "month": 12}))).await.expect("заключване");
    crate::periods::reopen(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "month": 12}))).await.expect("отваряне");
    // нов отчет след изготвянето → числата са се променили
    let (_, Json(rep2)) = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "report_date": "2031-11-10", "lines": [{"country": "DE", "gross": "119.00", "rate": "19", "currency": "EUR"}],
    }))).await.expect("втора чернова");
    let oid2 = rep2["id"].as_i64().expect("id2") as i32;
    crate::oss_reports::confirm(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid2)).await.expect("втори отчет");
    let Json(st1) = crate::oss_return::index(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_return::QuarterQ { year: Some("2031".into()), quarter: Some("4".into()) })).await.expect("състояние 2");
    assert_eq!(st1["stale"].as_bool(), Some(true));
    let err = crate::oss_return::submit(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "quarter": 4, "incoming_number": "ВХ-1"}))).await.expect_err("stale");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    crate::oss_return::prepare(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "quarter": 4}))).await.expect("наново");
    let Json(sub) = crate::oss_return::submit(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "quarter": 4, "submitted_at": "2032-01-20", "incoming_number": "ВХ-1"}))).await.expect("подаване");
    assert_eq!(sub["submitted"].as_bool(), Some(true));
    assert_eq!(sub["saved"]["incoming_number"].as_str(), Some("ВХ-1"));
    let err = crate::oss_return::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_return::QuarterQ { year: Some("2031".into()), quarter: Some("4".into()) })).await.expect_err("подадена не се трие");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let res = crate::oss_return::print(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_return::PrintQ { year: Some("2031".into()), quarter: Some("4".into()), format: Some("pdf".into()) })).await.expect("печат");
    let bytes = axum::body::to_bytes(res.into_body(), 10 * 1024 * 1024).await.unwrap();
    assert!(bytes.starts_with(b"%PDF"));
    crate::oss_return::unsubmit(State(f.st.clone()), f.headers.clone(), Json(json!({"year": 2031, "quarter": 4}))).await.expect("отмяна");
    assert_eq!(crate::oss_return::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss_return::QuarterQ { year: Some("2031".into()), quarter: Some("4".into()) })).await.unwrap(), axum::http::StatusCode::NO_CONTENT);
    for r in [oid, oid2] {
        let _ = crate::oss_reports::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(r)).await;
    }
    let _ = invoice_post::unpost_one(&f.st, f.company, aid).await;
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM invoice_oss WHERE id = {aid}")).await;
    let _ = invoice_read::wipe_invoice(&f.st.db, aid).await;
    for r in [rid, rid2] {
        let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM exchange_rates WHERE id = {r}")).await;
    }
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// Справка „OSS доставки“: ред по валута, карти, тримесечия, 4534 и Excel с 3 листа.
#[tokio::test]
async fn oss_deliveries_report() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    oss_on(&f).await;
    let rid = invoice_read::nid(&f.st.db, "exchange_rates").await.unwrap();
    invoice_read::exe(&f.st.db, &format!("INSERT INTO exchange_rates (id, currency_code, rate, rate_date, created_at) VALUES ({rid}, 'PLN', '4.255319', '2031-10-01', '')")).await.unwrap();
    let (_, Json(rep)) = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "report_date": "2031-10-15",
        "lines": [
            {"account_number": "702", "country": "DE", "gross": "119.00", "rate": "19", "currency": "EUR"},
            {"account_number": "702", "country": "PL", "gross": "246.00", "rate": "23", "currency": "PLN", "fx_rate": "0.235"},
        ],
    }))).await.expect("чернова");
    let oid = rep["id"].as_i64().expect("id") as i32;
    crate::oss_reports::confirm(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid)).await.expect("отчет");
    let (_, Json(av)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "direction": "out", "document_type": "01", "number": "T-OSS-AT",
        "issue_date": "2031-10-20", "due_date": "2031-10-20", "accounting_month": "2031-10",
        "counterpart_id": f.counterpart, "oss_country": "AT",
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "50.00", "vat_rate": "20", "net_amount": "50.00", "vat_amount": "10.00", "total_amount": "60.00"}],
    }))).await.expect("OSS фактура");
    let aid = av["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, aid).await.expect("пост");
    let filters = crate::oss_delivery::Filters {
        from: Some("2031-10-01".into()),
        to: Some("2031-12-31".into()),
        ..Default::default()
    };
    let built = crate::oss_delivery::sheet(&f.st, f.company, &filters).await.expect("справка");
    let b = &built.body;
    assert_eq!(b["rows"].as_array().unwrap().len(), 3, "държава × валута: {}", b["rows"]);
    assert_eq!(b["totals"]["base_eur"].as_str(), Some("197.00"));
    assert_eq!(b["totals"]["vat_eur"].as_str(), Some("39.81"));
    assert_eq!(b["by_source"]["reports"]["count"].as_i64(), Some(2));
    assert_eq!(b["by_source"]["invoices"]["count"].as_i64(), Some(1));
    assert_eq!(b["quarters"][0]["label"].as_str(), Some("2031-Q4"));
    assert_eq!(b["quarters"][0]["state"].as_str(), Some("не е изготвена"));
    let pl = b["vat_by_country"].as_array().unwrap().iter().find(|r| r["country"].as_str() == Some("PL")).expect("PL");
    assert_eq!(pl["charged"].as_str(), Some("10.81"));
    assert_eq!(b["account_movement"]["oss_net"].as_str(), Some("39.81"));
    assert_eq!(b["account_movement"]["closing"].as_str(), Some("39.81"));
    assert!(!b["warnings"].as_array().unwrap().is_empty(), "недеклариран месец: {}", b["warnings"]);
    let only_inv = crate::oss_delivery::Filters { source: Some("invoices".into()), ..filters.clone() };
    let bi = crate::oss_delivery::sheet(&f.st, f.company, &only_inv).await.expect("филтър");
    assert_eq!(bi.body["rows"].as_array().unwrap().len(), 1);
    let xlsx = crate::oss_delivery::xlsx(&f.st, f.company, &filters, true).await.expect("excel");
    assert!(xlsx.starts_with(b"PK"));
    let text = String::from_utf8_lossy(&xlsx);
    assert!(text.contains("sheet3.xml"), "три листа");
    let _ = crate::oss_reports::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid)).await;
    let _ = invoice_post::unpost_one(&f.st, f.company, aid).await;
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM invoice_oss WHERE id = {aid}")).await;
    let _ = invoice_read::wipe_invoice(&f.st.db, aid).await;
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM exchange_rates WHERE id = {rid}")).await;
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// Допустими тримесечия за корекция, курсова бележка и конвертиране на OSS
/// фактура в чужда валута.
#[tokio::test]
async fn oss_quarters_rates_and_fx() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    oss_on(&f).await;
    let Json(qs) = crate::oss::quarters(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::oss::MonthQ { month: Some("2031-11".into()) })).await.expect("тримесечия");
    let items = qs["items"].as_array().unwrap();
    assert_eq!(items.len(), 13, "текущото + 3 години назад");
    assert_eq!(items[0]["label"].as_str(), Some("2031-Q4"));
    assert_eq!(items[12]["label"].as_str(), Some("2028-Q4"));
    // първоначална фактура, към която са известията
    let (_, Json(sv)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "direction": "out", "document_type": "01", "number": "T-OSS-SELL",
        "issue_date": "2031-10-05", "due_date": "2031-10-05", "accounting_month": "2031-10",
        "counterpart_id": f.counterpart, "oss_country": "DE",
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "100.00", "vat_rate": "19", "net_amount": "100.00", "vat_amount": "19.00", "total_amount": "119.00"}],
    }))).await.expect("фактура");
    let sid = sv["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, sid).await.expect("пост");
    // корекция извън допустимите тримесечия се отказва
    let base = json!({
        "direction": "out", "document_type": "03", "number": "T-OSS-CN",
        "issue_date": "2031-11-10", "due_date": "2031-11-10", "accounting_month": "2031-11",
        "counterpart_id": f.counterpart, "oss_country": "DE", "original_invoice_id": sid,
        "lines": [{"product_id": f.product, "quantity": "0", "unit_price": "10.00", "vat_rate": "19", "net_amount": "-10.00", "vat_amount": "-1.90", "total_amount": "-11.90"}],
    });
    let mut bad = base.clone();
    bad["oss_quarter"] = json!("2020-Q1");
    let err = invoices::create(State(f.st.clone()), f.headers.clone(), Json(bad)).await.expect_err("старо тримесечие");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let mut ok = base.clone();
    ok["oss_quarter"] = json!("2031-Q3");
    let (code, Json(cv)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(ok)).await.expect("корекция");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    let cid = cv["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, cid).await.expect("пост");
    // два курса за една държава/валута → бележка „различни (по дати)“
    let rid = invoice_read::nid(&f.st.db, "exchange_rates").await.unwrap();
    invoice_read::exe(&f.st.db, &format!("INSERT INTO exchange_rates (id, currency_code, rate, rate_date, created_at) VALUES ({rid}, 'PLN', '4.255319', '2031-10-01', '')")).await.unwrap();
    for (date, fx) in [("2031-10-15", "0.235"), ("2031-10-20", "0.24")] {
        let (_, Json(rep)) = crate::oss_reports::create(State(f.st.clone()), f.headers.clone(), Json(json!({
            "report_date": date,
            "lines": [{"country": "PL", "gross": "246.00", "rate": "23", "currency": "PLN", "fx_rate": fx}],
        }))).await.expect("чернова");
        let oid = rep["id"].as_i64().expect("id") as i32;
        crate::oss_reports::confirm(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid)).await.expect("отчет");
    }
    // OSS фактура в PLN се конвертира по курса на фактурата
    let (_, Json(pv)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "direction": "out", "document_type": "01", "number": "T-OSS-AT",
        "issue_date": "2031-10-25", "due_date": "2031-10-25", "accounting_month": "2031-10",
        "counterpart_id": f.counterpart, "currency": "PLN", "currency_rate": "0.235",
        "oss_country": "PL",
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "200.00", "vat_rate": "23", "net_amount": "200.00", "vat_amount": "46.00", "total_amount": "246.00"}],
    }))).await.expect("PLN фактура");
    let pid = pv["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, pid).await.expect("пост");
    let filters = crate::oss_delivery::Filters { from: Some("2031-10-01".into()), to: Some("2031-12-31".into()), ..Default::default() };
    let built = crate::oss_delivery::sheet(&f.st, f.company, &filters).await.expect("справка");
    let pl = built.body["rows"].as_array().unwrap().iter().find(|r| r["label"].as_str().unwrap_or("").starts_with("PL")).expect("PL ред");
    assert_eq!(pl["rate_note"].as_str(), Some("различни (по дати)"), "{pl}");
    assert_eq!(pl["base_eur"].as_str(), Some("142.00"), "200×0.235 + 200×0.24 + 200×0.235 = {pl}");
    for iid in [pid, cid, sid] {
        let _ = invoice_post::unpost_one(&f.st, f.company, iid).await;
        let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM invoice_oss WHERE id = {iid}")).await;
        let _ = invoice_read::wipe_invoice(&f.st.db, iid).await;
    }
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM exchange_rates WHERE id = {rid}")).await;
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// ДДС операции: готовият списък, уникално име, заключване след запис и OSS правила.
#[tokio::test]
async fn vat_operations_nomenclature() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM vat_operations WHERE company_id = {} AND (name LIKE 'Тест%' OR name LIKE 'OSS DE%')", f.company)).await;
    let Json(list) = crate::vat_operations::index(State(f.st.clone()), f.headers.clone()).await.expect("списък");
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 34, "готови операции: {}", items.len());
    assert!(items.iter().any(|o| o["name"].as_str() == Some("Покупка за марж - без данъчен документ") && o["extra_code"].as_i64() == Some(30)));
    assert!(items.iter().any(|o| o["name"].as_str() == Some("Продажба по режим на маржа - износ (чл.146)") && o["vat_code"].as_i64() == Some(10)));
    let sales20 = items.iter().find(|o| o["name"].as_str() == Some("Продажби 20%")).expect("продажби 20");
    assert_eq!(sales20["rate"].as_str(), Some("20"));
    assert_eq!(sales20["rate_locked"].as_bool(), Some(true));
    // уникално име за категорията
    let err = crate::vat_operations::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "name": "Продажби 20%", "category": "customer", "vat_code": 1, "rate": "20",
        "counterpart_account_id": sales20["counterpart_account_id"], "vat_account_id": sales20["vat_account_id"],
    }))).await.expect_err("дублирано име");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // нова операция и заключване след запис
    let a411 = account_id(&f.st, f.company, "411").await;
    let a4532 = account_id(&f.st, f.company, "4532").await;
    let (code, Json(op)) = crate::vat_operations::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "name": "Тест операция 9%", "category": "customer", "vat_code": 2, "rate": "9",
        "counterpart_account_id": a411, "vat_account_id": a4532,
    }))).await.expect("нова операция");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    let oid = op["id"].as_i64().expect("id") as i32;
    let err = crate::vat_operations::update(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid), Json(json!({"vat_code": 1}))).await.expect_err("заключен код");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let Json(up) = crate::vat_operations::update(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid), Json(json!({"name": "Тест операция 9% — нова"}))).await.expect("име се сменя");
    assert_eq!(up["name"].as_str(), Some("Тест операция 9% — нова"));
    // грешна сметка за контрагента
    let a304 = account_id(&f.st, f.company, "304").await;
    let err = crate::vat_operations::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "name": "Тест грешна сметка", "category": "customer", "vat_code": 1, "rate": "20",
        "counterpart_account_id": a304, "vat_account_id": a4532,
    }))).await.expect_err("сметка извън групата");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // OSS операция само при включен режим и с пълен набор
    let err = crate::vat_operations::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "name": "OSS DE 19%", "category": "customer", "vat_code": 7, "extra_code": 33, "rate": "19",
        "counterpart_account_id": a411, "vat_account_id": a4532, "oss_country": "DE",
    }))).await.expect_err("изключен OSS");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let original = oss_reset(&f).await;
    oss_on(&f).await;
    let Json(stt) = crate::oss::status(State(f.st.clone()), f.headers.clone()).await.expect("статус");
    let a4534 = stt["account_id"].as_i64().expect("4534") as i32;
    let (oc, Json(oop)) = crate::vat_operations::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "name": "OSS DE 19% станд. - стоки", "category": "customer", "vat_code": 7, "extra_code": 33, "rate": "19",
        "counterpart_account_id": a411, "vat_account_id": a4534,
        "oss_country": "DE", "oss_rate_kind": "standard", "oss_supply_kind": "goods",
    }))).await.expect("OSS операция");
    assert_eq!(oc, axum::http::StatusCode::CREATED);
    let ooid = oop["id"].as_i64().expect("id") as i32;
    assert_eq!(oop["oss"].as_bool(), Some(true));
    let err = crate::vat_operations::update(State(f.st.clone()), f.headers.clone(), axum::extract::Path(ooid), Json(json!({"rate": "20"}))).await.expect_err("OSS замразена");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let err = crate::vat_operations::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "name": "OSS DE 19% пак", "category": "customer", "vat_code": 7, "extra_code": 33, "rate": "19",
        "counterpart_account_id": a411, "vat_account_id": a4534,
        "oss_country": "DE", "oss_rate_kind": "standard", "oss_supply_kind": "goods",
    }))).await.expect_err("дублирана OSS комбинация");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let _ = crate::vat_operations::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(ooid)).await;
    let _ = crate::vat_operations::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid)).await;
    oss_restore(&f, &original).await;
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM vat_operations WHERE company_id = {} AND name LIKE 'Тест%'", f.company)).await;
    purge(&f.st).await;
}

/// Избор на ДДС операция: автоматично по ставка, изрично на ред, грешна ставка.
#[tokio::test]
async fn vat_operation_selection_in_invoice() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let Json(list) = crate::vat_operations::index(State(f.st.clone()), f.headers.clone()).await.expect("операции");
    let items = list["items"].as_array().unwrap();
    let op20 = items.iter().find(|o| o["name"].as_str() == Some("Продажби 20%")).expect("20%");
    let op9 = items.iter().find(|o| o["name"].as_str() == Some("Продажби 9%")).expect("9%");
    let op20id = op20["id"].as_i64().unwrap();
    let op9id = op9["id"].as_i64().unwrap();
    let body = json!({
        "direction": "out", "document_type": "01", "number": "T-VOP-SELL",
        "issue_date": "2031-09-10", "due_date": "2031-09-10", "accounting_month": "2031-09",
        "counterpart_id": f.counterpart,
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "100.00", "vat_rate": "20", "net_amount": "100.00", "vat_amount": "20.00", "total_amount": "120.00"}],
    });
    let (code, Json(inv)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(body)).await.expect("фактура");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    assert_eq!(inv["vat_operation_id"].as_i64(), Some(op20id), "автоматично по ставка");
    assert_eq!(inv["lines"][0]["vat_operation_id"].as_i64(), Some(op20id));
    let id = inv["id"].as_i64().expect("id") as i32;
    // операция с друга ставка се отказва
    let mut bad = json!({
        "direction": "out", "document_type": "01", "number": "T-VOP-SELL",
        "issue_date": "2031-09-11", "due_date": "2031-09-11", "accounting_month": "2031-09",
        "counterpart_id": f.counterpart,
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "100.00", "vat_rate": "20", "net_amount": "100.00", "vat_amount": "20.00", "total_amount": "120.00", "vat_operation_id": op9id}],
    });
    bad["number"] = json!("T-VOP-SELL2");
    let err = invoices::create(State(f.st.clone()), f.headers.clone(), Json(bad)).await.expect_err("грешна ставка");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // изрична операция на документа се наследява от реда
    let mut ok = json!({
        "direction": "out", "document_type": "01", "number": "T-VOP-SELL3",
        "issue_date": "2031-09-12", "due_date": "2031-09-12", "accounting_month": "2031-09",
        "counterpart_id": f.counterpart, "vat_operation_id": op20id,
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "100.00", "vat_rate": "20", "net_amount": "100.00", "vat_amount": "20.00", "total_amount": "120.00"}],
    });
    let (c2, Json(inv2)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(ok.clone())).await.expect("изрична операция");
    assert_eq!(c2, axum::http::StatusCode::CREATED);
    assert_eq!(inv2["lines"][0]["vat_operation_id"].as_i64(), Some(op20id));
    let id2 = inv2["id"].as_i64().expect("id") as i32;
    let _ = invoice_read::wipe_invoice(&f.st.db, id).await;
    let _ = invoice_read::wipe_invoice(&f.st.db, id2).await;
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM invoice_vat_operation WHERE id = {id} OR id = {id2}")).await;
    let _ = ok;
    purge(&f.st).await;
}

/// Операцията води контировката и колоните в дневника; идентификаторът се проверява.
#[tokio::test]
async fn vat_operation_drives_posting_and_register() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let Json(list) = crate::vat_operations::index(State(f.st.clone()), f.headers.clone()).await.expect("операции");
    let items = list["items"].as_array().unwrap();
    let partial = items.iter().find(|o| o["name"].as_str() == Some("Покупки 20% с частичен ДК")).expect("частичен ДК");
    let vod = items.iter().find(|o| o["name"].as_str() == Some("ВОД")).expect("ВОД");
    let pid = partial["id"].as_i64().unwrap();
    let vid = vod["id"].as_i64().unwrap();
    let buy = create_invoice(&f, "T-VOP-BUY", "in", "01", "1", "100.00", "100.00", "20.00", "120.00", "2031-09-05").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_vat_operation SET operation_id = {pid} WHERE id = {buy}")).await.unwrap();
    for l in invoice_read::lines_of(&f.st.db, buy).await.unwrap() {
        invoice_read::exe(&f.st.db, &format!("DELETE FROM invoice_line_vat_operation WHERE id = {}", l.id)).await.unwrap();
        invoice_read::exe(&f.st.db, &format!("INSERT INTO invoice_line_vat_operation (id, operation_id) VALUES ({}, {pid})", l.id)).await.unwrap();
    }
    invoice_post::post_one(&f.st, f.company, buy).await.expect("пост покупка");
    let jl = journal_cents(&f, buy).await;
    let vat_acc = partial["vat_account_id"].as_i64().unwrap();
    let rows = invoice_read::qry(&f.st.db, &format!("SELECT number FROM accounts WHERE id = {vat_acc}")).await.unwrap();
    let vat_num = db::cell_str(&rows[0], 0);
    assert!(jl.iter().any(|(n, d, v)| n == &vat_num && d == "debit" && *v == 2000), "ДДС по сметката на операцията: {jl:?}");
    let Json(reg) = crate::vat::registers(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat::PeriodQ { period: Some("2031-09".into()), kind: None })).await.expect("дневници");
    let pr = reg["purchases"].as_array().unwrap().iter().find(|l| l["document_number"].as_str() == Some("T-VOP-BUY")).expect("ред покупки");
    assert_eq!(pr["base_partial"].as_str(), Some("100.00"));
    assert_eq!(pr["vat_partial"].as_str(), Some("20.00"));
    // ВОД: продажба с код 4 и ставка 0
    let sell = create_invoice(&f, "T-VOP-VOD", "out", "01", "1", "100.00", "100.00", "0.00", "100.00", "2031-09-10").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_lines SET vat_rate = '0' WHERE invoice_id = {sell}")).await.unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_vat_operation SET operation_id = {vid} WHERE id = {sell}")).await.unwrap();
    for l in invoice_read::lines_of(&f.st.db, sell).await.unwrap() {
        invoice_read::exe(&f.st.db, &format!("DELETE FROM invoice_line_vat_operation WHERE id = {}", l.id)).await.unwrap();
        invoice_read::exe(&f.st.db, &format!("INSERT INTO invoice_line_vat_operation (id, operation_id) VALUES ({}, {vid})", l.id)).await.unwrap();
    }
    invoice_post::post_one(&f.st, f.company, sell).await.expect("пост ВОД");
    let Json(reg2) = crate::vat::registers(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat::PeriodQ { period: Some("2031-09".into()), kind: None })).await.expect("дневници 2");
    let sr = reg2["sales"].as_array().unwrap().iter().find(|l| l["document_number"].as_str() == Some("T-VOP-VOD")).expect("ред ВОД");
    assert_eq!(sr["base_vod"].as_str(), Some("100.00"));
    // невалиден идентификатор спира осчетоводяването
    let bad = create_invoice(&f, "T-VOP-BAD", "out", "01", "1", "100.00", "100.00", "20.00", "120.00", "2031-09-12").await;
    invoice_read::exe(&f.st.db, &format!("UPDATE invoices SET document_type = '10' WHERE id = {bad}")).await.unwrap();
    let op20 = items.iter().find(|o| o["name"].as_str() == Some("Продажби 20%")).expect("20%");
    let o20 = op20["id"].as_i64().unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_vat_operation SET operation_id = {o20} WHERE id = {bad}")).await.unwrap();
    for l in invoice_read::lines_of(&f.st.db, bad).await.unwrap() {
        invoice_read::exe(&f.st.db, &format!("DELETE FROM invoice_line_vat_operation WHERE id = {}", l.id)).await.unwrap();
        invoice_read::exe(&f.st.db, &format!("INSERT INTO invoice_line_vat_operation (id, operation_id) VALUES ({}, {o20})", l.id)).await.unwrap();
    }
    let err = invoice_post::post_one(&f.st, f.company, bad).await.expect_err("невалиден идентификатор");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    for id in [buy, sell, bad] {
        let _ = invoice_post::unpost_one(&f.st, f.company, id).await;
    }
    purge(&f.st).await;
}

/// Марж, OSS и протокол по чл.117 се разпознават от операциите.
#[tokio::test]
async fn vat_operation_special_regimes() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    let Json(list) = crate::vat_operations::index(State(f.st.clone()), f.headers.clone()).await.expect("операции");
    let items = list["items"].as_array().unwrap();
    let mbuy = items.iter().find(|o| o["name"].as_str() == Some("Покупка за марж - без данъчен документ")).expect("марж покупка");
    let msell = items.iter().find(|o| o["name"].as_str() == Some("Продажба по режим на маржа")).expect("марж продажба");
    let vop = items.iter().find(|o| o["name"].as_str() == Some("ВОП")).expect("ВОП");
    // марж през операциите
    let buy = create_invoice(&f, "T-VOP-MBUY", "in", "01", "1", "5800.00", "5800.00", "0.00", "5800.00", "2031-09-05").await;
    let mid = mbuy["id"].as_i64().unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_vat_operation SET operation_id = {mid} WHERE id = {buy}")).await.unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'purchase_no_doc' WHERE id = {buy}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, buy).await.expect("пост");
    let sell = create_invoice(&f, "T-VOP-MSELL", "out", "01", "1", "8000.00", "8000.00", "0.00", "8000.00", "2031-09-20").await;
    let msid = msell["id"].as_i64().unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_vat_operation SET operation_id = {msid} WHERE id = {sell}")).await.unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_extra SET margin_kind = 'sale' WHERE id = {sell}")).await.unwrap();
    invoice_post::post_one(&f.st, f.company, sell).await.expect("пост");
    let Json(pv) = crate::vat_margin::show(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat_margin::MonthQ { month: Some("2031-09".into()) })).await.expect("преглед");
    assert!(pv["blocks"].as_array().unwrap().is_empty(), "{}", pv["blocks"]);
    let Json(mc) = crate::vat_margin::create(State(f.st.clone()), f.headers.clone(), Json(json!({"month": "2031-09"}))).await.expect("протокол");
    assert_eq!(mc["created"].as_array().unwrap().len(), 1);
    let _ = crate::vat_margin::delete(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat_margin::MonthQ { month: Some("2031-09".into()) })).await;
    // ВОП операцията иска протокол по чл.117
    let vbuy = create_invoice(&f, "T-VOP-BUY", "in", "01", "1", "100.00", "100.00", "20.00", "120.00", "2031-10-05").await;
    let vid = vop["id"].as_i64().unwrap();
    invoice_read::exe(&f.st.db, &format!("UPDATE invoice_vat_operation SET operation_id = {vid} WHERE id = {vbuy}")).await.unwrap();
    for l in invoice_read::lines_of(&f.st.db, vbuy).await.unwrap() {
        invoice_read::exe(&f.st.db, &format!("DELETE FROM invoice_line_vat_operation WHERE id = {}", l.id)).await.unwrap();
        invoice_read::exe(&f.st.db, &format!("INSERT INTO invoice_line_vat_operation (id, operation_id) VALUES ({}, {vid})", l.id)).await.unwrap();
    }
    invoice_post::post_one(&f.st, f.company, vbuy).await.expect("пост ВОП");
    let Json(pv2) = crate::vat_margin::show(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat_margin::MonthQ { month: Some("2031-10".into()) })).await.expect("преглед 2");
    assert_eq!(pv2["unissued_117"].as_i64(), Some(1), "ВОП операцията иска протокол");
    // OSS операция
    oss_on(&f).await;
    let Json(stt) = crate::oss::status(State(f.st.clone()), f.headers.clone()).await.expect("статус");
    let a4534 = stt["account_id"].as_i64().unwrap() as i32;
    let a411 = account_id(&f.st, f.company, "411").await;
    let (oc, Json(oop)) = crate::vat_operations::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "name": "OSS DE 19% станд. - стоки", "category": "customer", "vat_code": 7, "extra_code": 33, "rate": "19",
        "counterpart_account_id": a411, "vat_account_id": a4534,
        "oss_country": "DE", "oss_rate_kind": "standard", "oss_supply_kind": "goods",
    }))).await.expect("OSS операция");
    assert_eq!(oc, axum::http::StatusCode::CREATED);
    let ossid = oop["id"].as_i64().unwrap();
    let (sc, Json(osell)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "direction": "out", "document_type": "01", "number": "T-VOP-OSS",
        "issue_date": "2031-10-20", "due_date": "2031-10-20", "accounting_month": "2031-10",
        "counterpart_id": f.counterpart, "vat_operation_id": ossid,
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "100.00", "vat_rate": "19", "net_amount": "100.00", "vat_amount": "19.00", "total_amount": "119.00"}],
    }))).await.expect("OSS фактура");
    assert_eq!(sc, axum::http::StatusCode::CREATED);
    assert_eq!(osell["oss_country"].as_str(), Some("DE"), "OSS се разпознава от операцията");
    let osid = osell["id"].as_i64().unwrap() as i32;
    invoice_post::post_one(&f.st, f.company, osid).await.expect("пост OSS");
    let jl = journal_cents(&f, osid).await;
    assert!(jl.contains(&("4534".to_string(), "credit".to_string(), 1900)), "{jl:?}");
    let _ = crate::vat_operations::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(ossid as i32)).await;
    for id in [buy, sell, vbuy, osid] {
        let _ = invoice_post::unpost_one(&f.st, f.company, id).await;
    }
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// Фактура в USD се контира в EUR по курса на ЕЦБ; оригиналът се пази в реда.
#[tokio::test]
async fn invoice_foreign_currency_posts_in_eur() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let (code, Json(inv)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "direction": "out", "document_type": "01", "number": "T-FX-SELL",
        "issue_date": "2031-09-15", "due_date": "2031-09-15", "accounting_month": "2031-09",
        "counterpart_id": f.counterpart, "currency": "USD", "currency_rate": "1.0855",
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "100.00", "vat_rate": "20", "net_amount": "100.00", "vat_amount": "20.00", "total_amount": "120.00"}],
    }))).await.expect("USD фактура");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    let id = inv["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, id).await.expect("пост");
    let rows = invoice_read::qry(&f.st.db, &format!("SELECT account_number, direction, amount, currency, fx_quantity, fx_rate FROM journal_lines WHERE entry_id = (SELECT journal_entry_id FROM invoice_extra WHERE id = {id}) ORDER BY id")).await.unwrap();
    let got: Vec<(String, String, String)> = rows.iter().map(|r| (db::cell_str(r, 0), db::cell_str(r, 1), db::cell_str(r, 2))).collect();
    assert_eq!(got, vec![
        ("411".to_string(), "debit".to_string(), "110.55".to_string()),
        ("702".to_string(), "credit".to_string(), "92.12".to_string()),
        ("4532".to_string(), "credit".to_string(), "18.42".to_string()),
        ("724".to_string(), "credit".to_string(), "0.01".to_string()),
    ], "контировка в EUR с курсова разлика: {got:?}");
    assert_eq!(db::cell_str(&rows[0], 3), "USD");
    assert_eq!(db::cell_str(&rows[0], 4), "120.00");
    assert_eq!(db::cell_str(&rows[0], 5), "0.921234");
    let Json(reg) = crate::vat::registers(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat::PeriodQ { period: Some("2031-09".into()), kind: None })).await.expect("дневници");
    let sr = reg["sales"].as_array().unwrap().iter().find(|l| l["document_number"].as_str() == Some("T-FX-SELL")).expect("ред");
    assert_eq!(sr["base_20"].as_str(), Some("92.12"));
    assert_eq!(sr["vat_20"].as_str(), Some("18.42"));
    let (c2, Json(inv2)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "direction": "out", "document_type": "01", "number": "T-FX-SELL",
        "issue_date": "2031-09-16", "due_date": "2031-09-16", "accounting_month": "2031-09",
        "counterpart_id": f.counterpart, "currency": "USD", "currency_rate": "0",
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "100.00", "vat_rate": "20", "net_amount": "100.00", "vat_amount": "20.00", "total_amount": "120.00"}],
    }))).await.expect("втора фактура");
    assert_eq!(c2, axum::http::StatusCode::CREATED);
    let id2 = inv2["id"].as_i64().expect("id") as i32;
    let err = invoice_post::post_one(&f.st, f.company, id2).await.expect_err("без курс");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let _ = invoice_post::unpost_one(&f.st, f.company, id).await;
    purge(&f.st).await;
}

/// Масова редакция на двете сметки и заключване на сметка, ползвана от операция.
#[tokio::test]
async fn vat_operations_mass_edit_and_account_lock() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let original = oss_reset(&f).await;
    let _ = crate::vat_operations::index(State(f.st.clone()), f.headers.clone()).await.expect("операции");
    let a411 = account_id(&f.st, f.company, "411").await;
    let a4531 = account_id(&f.st, f.company, "4531").await;
    let a4532 = account_id(&f.st, f.company, "4532").await;
    let (code, Json(op)) = crate::vat_operations::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "name": "Тест масова", "category": "customer", "vat_code": 1, "rate": "20",
        "counterpart_account_id": a411, "vat_account_id": a4532,
    }))).await.expect("тестова операция");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    let oid = op["id"].as_i64().expect("id") as i32;
    let Json(m) = crate::vat_operations::mass_accounts(State(f.st.clone()), f.headers.clone(), Json(json!({
        "ids": [oid], "vat_account_id": a4531,
    }))).await.expect("масова редакция");
    assert_eq!(m["updated"].as_i64(), Some(1));
    let rows = invoice_read::qry(&f.st.db, &format!("SELECT vat_account_id FROM vat_operations WHERE id = {oid}")).await.unwrap();
    assert_eq!(db::cell_i32(&rows[0]), a4531);
    // сметката се заключва: не се трие и не сменя аналитичността си
    let err = crate::master::account_delete(State(f.st.clone()), f.headers.clone(), axum::extract::Path(a4531)).await.expect_err("изтриване");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let err = crate::master::account_update(State(f.st.clone()), f.headers.clone(), axum::extract::Path(a4531), Json(json!({"analytic_type": "counterpart"}))).await.expect_err("аналитичност");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    // име и сметки на операцията остават редактируеми
    let Json(up) = crate::vat_operations::update(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid), Json(json!({"name": "Тест масова — нова", "vat_account_id": a4532}))).await.expect("редакция");
    assert_eq!(up["name"].as_str(), Some("Тест масова — нова"));
    // OSS: масовата смяна на ДДС сметката се отказва
    oss_on(&f).await;
    let Json(stt) = crate::oss::status(State(f.st.clone()), f.headers.clone()).await.expect("статус");
    let a4534 = stt["account_id"].as_i64().expect("4534") as i32;
    let (oc, Json(oop)) = crate::vat_operations::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "name": "OSS DE 19% станд. - стоки", "category": "customer", "vat_code": 7, "extra_code": 33, "rate": "19",
        "counterpart_account_id": a411, "vat_account_id": a4534,
        "oss_country": "DE", "oss_rate_kind": "standard", "oss_supply_kind": "goods",
    }))).await.expect("OSS операция");
    assert_eq!(oc, axum::http::StatusCode::CREATED);
    let ooid = oop["id"].as_i64().expect("id") as i32;
    let err = crate::vat_operations::mass_accounts(State(f.st.clone()), f.headers.clone(), Json(json!({"vat_account_id": a4532}))).await.expect_err("OSS масова");
    assert_eq!(err.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let detail = err.1 .0["detail"].as_str().unwrap_or("");
    assert!(detail.contains("OSS режим"), "{detail}");
    let _ = crate::vat_operations::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(ooid)).await;
    let _ = crate::vat_operations::remove(State(f.st.clone()), f.headers.clone(), axum::extract::Path(oid)).await;
    oss_restore(&f, &original).await;
    purge(&f.st).await;
}

/// Протокол по чл.117 при ВОП на стоки и материали: влиза и в двата дневника
/// (покупки с данъчен кредит, продажби с начислен ДДС) и се нетира до нула.
#[tokio::test]
async fn protocol_117_goods_enters_both_journals() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let (code, Json(inv)) = invoices::create(State(f.st.clone()), f.headers.clone(), Json(json!({
        "direction": "in", "document_type": "01", "number": "T-117-GOODS",
        "issue_date": "2031-11-05", "due_date": "2031-11-05", "accounting_month": "2031-11",
        "counterpart_id": f.counterpart, "exclude_vat": 1,
        "lines": [{"product_id": f.product, "quantity": "1", "unit_price": "1000.00", "vat_rate": "0", "net_amount": "1000.00", "vat_amount": "0.00", "total_amount": "1000.00"}],
    }))).await.expect("ВОП фактура");
    assert_eq!(code, axum::http::StatusCode::CREATED);
    let src = inv["id"].as_i64().expect("id") as i32;
    invoice_post::post_one(&f.st, f.company, src).await.expect("пост ВОП");
    let (pc, Json(p)) = crate::invoice_special::issue_protocol(State(f.st.clone()), f.headers.clone(), axum::extract::Path(src), Some(Json(json!({"number": "T-117-P", "vat_article": "чл. 117"})))).await.expect("протокол");
    assert_eq!(pc, axum::http::StatusCode::CREATED);
    let pid = p["id"].as_i64().expect("id") as i32;
    assert_eq!(p["document_type"].as_str(), Some("09"));
    invoice_post::post_one(&f.st, f.company, pid).await.expect("пост протокол");
    let Json(reg) = crate::vat::registers(State(f.st.clone()), f.headers.clone(), axum::extract::Query(crate::vat::PeriodQ { period: Some("2031-11".into()), kind: None })).await.expect("дневници");
    let pr = reg["purchases"].as_array().unwrap().iter().find(|l| l["document_number"].as_str() == Some("T-117-P")).expect("ред в покупки");
    assert_eq!(pr["base_full_credit"].as_str(), Some("1000.00"));
    assert_eq!(pr["vat_full_credit"].as_str(), Some("200.00"));
    let sr = reg["sales"].as_array().unwrap().iter().find(|l| l["document_number"].as_str() == Some("T-117-P")).expect("ред в продажби");
    assert_eq!(sr["vop_sales_base"].as_str(), Some("1000.00"));
    assert_eq!(sr["vop_sales_vat"].as_str(), Some("200.00"));
    let cells = &reg["cells"];
    assert_eq!(cells["01-31"].as_str(), Some("1000.00"));
    assert_eq!(cells["01-41"].as_str(), Some("200.00"));
    assert_eq!(cells["01-12"].as_str(), Some("1000.00"));
    assert_eq!(cells["01-22"].as_str(), Some("200.00"));
    assert_eq!(cells["01-50"].as_str(), Some("0.00"), "ДДС за внасяне се нетира до нула");
    let _ = invoice_post::unpost_one(&f.st, f.company, pid).await;
    let _ = invoice_post::unpost_one(&f.st, f.company, src).await;
    purge(&f.st).await;
}

/// Копиране на операции от друга фирма: сметките се превеждат по номер.
#[tokio::test]
async fn vat_operations_copy_from_other_company() {
    let _lock = LOCK.lock().await;
    let Some(f) = fixture().await else { return };
    let companies = invoice_read::qry(&f.st.db, "SELECT id FROM companies ORDER BY id").await.unwrap();
    let other = companies.iter().map(|r| db::cell_i32(r)).find(|id| *id != f.company);
    let Some(other) = other else { purge(&f.st).await; return };
    let _ = crate::vat_operations::index(State(f.st.clone()), f.headers.clone()).await.expect("операции");
    let a411 = account_id(&f.st, f.company, "411").await;
    let a4532 = account_id(&f.st, f.company, "4532").await;
    // уникална операция във фирмата източник
    let src_ops = invoice_read::qry(&f.st.db, &format!("SELECT id FROM vat_operations WHERE company_id = {other} AND name = 'Тест копиране'")).await.unwrap();
    for r in &src_ops {
        let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM vat_operations WHERE id = {}", db::cell_i32(r))).await;
    }
    let id = invoice_read::nid(&f.st.db, "vat_operations").await.unwrap();
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let src411 = account_id(&f.st, other, "411").await;
    let src4532 = account_id(&f.st, other, "4532").await;
    invoice_read::exe(&f.st.db, &format!(
        "INSERT INTO vat_operations (id, company_id, name, category, vat_code, extra_code, rate, counterpart_account_id, vat_account_id, protocol_117, protocol_kind, protocol_scope, oss_country, oss_rate_kind, oss_supply_kind, created_at) \
         VALUES ({id}, {other}, 'Тест копиране', 'customer', 1, 0, '20', {src411}, {src4532}, 0, '', '', '', '', '', {})", db::lit(&now)
    )).await.unwrap();
    let Json(res) = crate::vat_operations::copy_from(State(f.st.clone()), f.headers.clone(), Json(json!({"source_company_id": other}))).await.expect("копиране");
    assert_eq!(res["copied"].as_i64(), Some(1), "{}", res);
    let copied = invoice_read::qry(&f.st.db, &format!("SELECT counterpart_account_id, vat_account_id FROM vat_operations WHERE company_id = {} AND name = 'Тест копиране'", f.company)).await.unwrap();
    assert_eq!(db::cell_i32_at(&copied[0], 0), a411, "сметката е преведена по номер");
    assert_eq!(db::cell_i32_at(&copied[0], 1), a4532);
    // повторно копиране прескача същите имена
    let Json(again) = crate::vat_operations::copy_from(State(f.st.clone()), f.headers.clone(), Json(json!({"source_company_id": other}))).await.expect("повторно");
    assert_eq!(again["copied"].as_i64(), Some(0));
    assert!(again["skipped"].as_i64().unwrap_or(0) >= 1);
    let _ = invoice_read::exe(&f.st.db, &format!("DELETE FROM vat_operations WHERE name = 'Тест копиране'")).await;
    let _ = a411;
    purge(&f.st).await;
}
