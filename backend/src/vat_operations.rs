//! ДДС операции на фирмата (09-Настройки → 02-ДДС операции). Операцията решава
//! колоната в дневника, ставката, данъчния кредит, двете сметки, протокола по
//! чл.117 и специалните режими (марж 30, ОТУ 31/32, OSS 33).
//! След запис категорията, ставката и кодовете се заключват; OSS операцията —
//! още по-строго (само име и сметка на контрагента).

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Map, Value};

use crate::db::{cell_i32_at, cell_str, lit, Db};
use crate::form::{self, active_or_one, auth_sub};
use crate::invoice_read;
use crate::oss;
use crate::oss_rates;
use crate::{api_err, AppState, ApiError};

const PURCHASE_CODES: &[i32] = &[0, 1, 2, 3, 4, 5];
const SALES_CODES: &[i32] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
const PROTOCOL_KINDS: &[&str] = &["ВОП", "Услуга", "Газ/ел.енергия", "Чл.161 ЗДДС", "Придобиващ тристранна операция", "Доставки по чл.163а"];

/// Код → фиксирана ставка. None означава редактируема ставка.
fn fixed_rate(category: &str, code: i32) -> Option<&'static str> {
    if category == "supplier" {
        return match code {
            0 | 3 | 4 | 5 => Some("0"),
            _ => None,
        };
    }
    match code {
        1 => Some("20"),
        2 => Some("9"),
        7 => None,
        _ => Some("0"),
    }
}

fn extra_allowed(category: &str, extra: i32) -> bool {
    if category == "supplier" {
        matches!(extra, 0 | 20 | 21 | 30 | 31 | 32)
    } else {
        matches!(extra, 0 | 1 | 2 | 3 | 20 | 21 | 30 | 31 | 33)
    }
}

/// Автоматичен белег за VIES при продажби.
fn auto_extra(category: &str, code: i32, extra: i32) -> i32 {
    if category == "customer" && extra == 0 {
        return match code {
            4 => 1,
            9 => 2,
            5 => 3,
            _ => 0,
        };
    }
    extra
}

fn text(obj: &Map<String, Value>, key: &str) -> String {
    form::str_field(obj, key).ok().flatten().unwrap_or_default().trim().to_string()
}

async fn account_by_number(db: &Db, company: i32, number: &str) -> i32 {
    invoice_read::qry(db, &format!("SELECT id FROM accounts WHERE company_id = {company} AND number = {}", lit(number)))
        .await
        .ok()
        .and_then(|r| r.first().map(|x| cell_i32_at(x, 0)))
        .unwrap_or(0)
}

fn account_group_ok(number: &str, counterpart: bool) -> bool {
    let n: i32 = number.parse().unwrap_or(0);
    if counterpart {
        n == 401 || n == 411 || (403..=409).contains(&n) || (413..=419).contains(&n)
    } else {
        (4530..=4539).contains(&n) || n == 453
    }
}

async fn check_account_group(db: &Db, company: i32, id: i32, counterpart: bool) -> Result<(), ApiError> {
    let number = invoice_read::qry(db, &format!("SELECT number FROM accounts WHERE id = {id} AND company_id = {company}"))
        .await?
        .first()
        .map(|r| cell_str(r, 0))
        .unwrap_or_default();
    if id <= 0 || !account_group_ok(&number, counterpart) {
        return Err(api_err(
            StatusCode::UNPROCESSABLE_ENTITY,
            if counterpart {
                "сметката за контрагента е задължителна (401, 411 или подсметка от същата група)"
            } else {
                "ДДС сметката е задължителна при ненулева ставка (от група 453)"
            },
        ));
    }
    Ok(())
}

async fn check_accounts(db: &Db, company: i32, cp: i32, vat: i32, rate: &str) -> Result<(), ApiError> {
    let cpn = if cp > 0 {
        invoice_read::qry(db, &format!("SELECT number FROM accounts WHERE id = {cp} AND company_id = {company}"))
            .await?
            .first()
            .map(|r| cell_str(r, 0))
            .unwrap_or_default()
    } else {
        String::new()
    };
    if cp <= 0 || !account_group_ok(&cpn, true) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "сметката за контрагента е задължителна (401, 411 или подсметка от същата група)"));
    }
    let nonzero = crate::dec::or0(rate) > 0;
    if nonzero {
        let vn = if vat > 0 {
            invoice_read::qry(db, &format!("SELECT number FROM accounts WHERE id = {vat} AND company_id = {company}"))
                .await?
                .first()
                .map(|r| cell_str(r, 0))
                .unwrap_or_default()
        } else {
            String::new()
        };
        if vat <= 0 || !account_group_ok(&vn, false) {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "ДДС сметката е задължителна при ненулева ставка (от група 453)"));
        }
    }
    Ok(())
}

struct Op {
    name: String,
    category: String,
    vat_code: i32,
    extra_code: i32,
    rate: String,
    cp: i32,
    vat: i32,
    protocol: i32,
    protocol_kind: String,
    protocol_scope: String,
    oss_country: String,
    oss_rate_kind: String,
    oss_supply_kind: String,
}

fn op_json(r: &crate::db::Row) -> Value {
    json!({
        "id": cell_i32_at(r, 0),
        "name": cell_str(r, 2),
        "category": cell_str(r, 3),
        "vat_code": cell_i32_at(r, 4),
        "extra_code": cell_i32_at(r, 5),
        "rate": cell_str(r, 6),
        "counterpart_account_id": cell_i32_at(r, 7),
        "vat_account_id": cell_i32_at(r, 8),
        "protocol_117": cell_i32_at(r, 9),
        "protocol_kind": cell_str(r, 10),
        "protocol_scope": cell_str(r, 11),
        "oss_country": cell_str(r, 12),
        "oss_rate_kind": cell_str(r, 13),
        "oss_supply_kind": cell_str(r, 14),
        "created_at": cell_str(r, 15),
        "rate_locked": fixed_rate(&cell_str(r, 3), cell_i32_at(r, 4)).is_some(),
        "oss": cell_i32_at(r, 5) == 33,
    })
}

const SEL: &str = "SELECT id, company_id, name, category, vat_code, extra_code, rate, counterpart_account_id, vat_account_id, protocol_117, protocol_kind, protocol_scope, oss_country, oss_rate_kind, oss_supply_kind, created_at FROM vat_operations";

async fn parse_op(st: &AppState, company: i32, obj: &Map<String, Value>, existing: Option<&Value>) -> Result<Op, ApiError> {
    let category = match existing {
        Some(e) => e["category"].as_str().unwrap_or("supplier").to_string(),
        None => {
            let c = text(obj, "category");
            if c != "supplier" && c != "customer" {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "категорията е Доставчик (supplier) или Клиент (customer)"));
            }
            c
        }
    };
    let vat_code = match existing {
        Some(e) => e["vat_code"].as_i64().unwrap_or(0) as i32,
        None => {
            let c = form::i32_field(obj, "vat_code")?.unwrap_or(-1);
            let ok = if category == "supplier" { PURCHASE_CODES.contains(&c) } else { SALES_CODES.contains(&c) };
            if !ok {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалиден код „Операция по ДДС“ за категорията"));
            }
            c
        }
    };
    let mut extra_code = match existing {
        Some(e) => e["extra_code"].as_i64().unwrap_or(0) as i32,
        None => form::i32_field(obj, "extra_code")?.unwrap_or(0),
    };
    if !extra_allowed(&category, extra_code) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "невалидна „Допълнителна операция по ДДС“ за категорията"));
    }
    extra_code = auto_extra(&category, vat_code, extra_code);
    if extra_code == 33 {
        if !oss::enabled(&st.db, company).await {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS операция се създава само във фирма с включен OSS режим"));
        }
        if category != "customer" {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS режимът в Съюза е само за продажби (Клиент)"));
        }
    }
    let rate = match fixed_rate(&category, vat_code) {
        Some(r) => r.to_string(),
        None => {
            let raw = text(obj, "rate");
            let v = crate::dec::or0(&raw);
            if v < 0 {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "ставката не може да е отрицателна"));
            }
            if extra_code == 33 && v <= 0 {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS операцията изисква чуждата ставка (положителна)"));
            }
            crate::dec::text(v, 2)
        }
    };
    let name = text(obj, "name");
    if name.is_empty() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "наименованието е задължително"));
    }
    let dup = invoice_read::qry(
        &st.db,
        &format!("SELECT id FROM vat_operations WHERE company_id = {company} AND category = {} AND name = {}", lit(&category), lit(&name)),
    )
    .await?;
    let same_id = existing.map(|e| e["id"].as_i64().unwrap_or(0)).unwrap_or(0);
    if dup.iter().any(|r| cell_i32_at(r, 0) as i64 != same_id) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "съществува счетоводна операция със същото име за същата категория"));
    }
    let cp = form::i32_field(obj, "counterpart_account_id")?.unwrap_or(0);
    let vat = form::i32_field(obj, "vat_account_id")?.unwrap_or(0);
    check_accounts(&st.db, company, cp, vat, &rate).await?;
    let protocol = if category == "supplier" { form::i32_field(obj, "protocol_117")?.unwrap_or(0) } else { 0 };
    let protocol_kind = text(obj, "protocol_kind");
    if protocol == 1 && !PROTOCOL_KINDS.contains(&protocol_kind.as_str()) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "видът на протокола по чл.117 е задължителен"));
    }
    let protocol_scope = {
        let s = text(obj, "protocol_scope");
        if s.is_empty() { "Дневник покупки/продажби".to_string() } else { s }
    };
    let (oss_country, oss_rate_kind, oss_supply_kind) = if extra_code == 33 {
        let c = text(obj, "oss_country").to_ascii_uppercase();
        let co = oss_rates::find(&c).ok_or_else(|| api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS операцията изисква държава по потребление"))?;
        let rk = {
            let s = text(obj, "oss_rate_kind");
            if s.is_empty() { "standard".to_string() } else { s }
        };
        let sk = {
            let s = text(obj, "oss_supply_kind");
            if s.is_empty() { "goods".to_string() } else { s }
        };
        if rk != "standard" && rk != "reduced" {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "видът ставка е стандартна или намалена"));
        }
        if sk != "goods" && sk != "services" {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "видът доставка е стоки или услуги"));
        }
        if co.goods_only && sk == "services" {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "Северна Ирландия (XI) е в OSS само за стоки"));
        }
        let same = invoice_read::qry(
            &st.db,
            &format!(
                "SELECT id FROM vat_operations WHERE company_id = {company} AND extra_code = 33 AND oss_country = {} AND rate = {} AND oss_rate_kind = {} AND oss_supply_kind = {}",
                lit(&c), lit(&rate), lit(&rk), lit(&sk)
            ),
        )
        .await?;
        if same.iter().any(|r| cell_i32_at(r, 0) as i64 != same_id) {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "вече има OSS операция със същата държава, ставка, вид ставка и вид доставка"));
        }
        (c, rk, sk)
    } else {
        (String::new(), String::new(), String::new())
    };
    // марж и ОТУ: допустими комбинации с основната операция
    if extra_code == 30 || extra_code == 31 {
        let ok = if category == "supplier" {
            matches!(vat_code, 0 | 3 | 4) || (extra_code == 30 && vat_code == 0)
        } else {
            matches!(vat_code, 1 | 10) && crate::dec::or0(&rate) == 0
        };
        if !ok {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "марж/ОТУ се комбинира само с допустимите основни операции (покупка 0/3/4; продажба 1/10 със ставка 0%)"));
        }
    }
    if extra_code == 32 && (category != "supplier" || !matches!(vat_code, 0 | 3 | 4)) {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "ОТУ извън ЕС е само за покупка с код 0, 3 или 4"));
    }
    Ok(Op { name, category, vat_code, extra_code, rate, cp, vat, protocol, protocol_kind, protocol_scope, oss_country, oss_rate_kind, oss_supply_kind })
}

async fn insert(st: &AppState, company: i32, o: &Op) -> Result<i32, ApiError> {
    let id = invoice_read::nid(&st.db, "vat_operations").await?;
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    invoice_read::exe(
        &st.db,
        &format!(
            "INSERT INTO vat_operations (id, company_id, name, category, vat_code, extra_code, rate, counterpart_account_id, vat_account_id, \
             protocol_117, protocol_kind, protocol_scope, oss_country, oss_rate_kind, oss_supply_kind, created_at) \
             VALUES ({id}, {company}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
            lit(&o.name), lit(&o.category), o.vat_code, o.extra_code, lit(&o.rate), o.cp, o.vat,
            o.protocol, lit(&o.protocol_kind), lit(&o.protocol_scope), lit(&o.oss_country), lit(&o.oss_rate_kind), lit(&o.oss_supply_kind), lit(&now)
        ),
    )
    .await?;
    Ok(id)
}

/// Готовите операции за нова фирма (34), със сметките от сметкоплана ѝ.
pub(crate) async fn ensure_defaults(st: &AppState, company: i32) -> Result<usize, ApiError> {
    let rows = invoice_read::qry(&st.db, &format!("SELECT id FROM vat_operations WHERE company_id = {company}")).await?;
    if !rows.is_empty() {
        return Ok(0);
    }
    let a401 = account_by_number(&st.db, company, "401").await;
    let a411 = account_by_number(&st.db, company, "411").await;
    let a4531 = crate::invoice_post::acct_or_create(st, company, "4531", "Начислен данък върху добавената стойност за покупките").await?.id;
    let a4532 = crate::invoice_post::acct_or_create(st, company, "4532", "Начислен данък върху добавената стойност за продажбите").await?.id;
    let a4537 = crate::invoice_post::acct_or_create(st, company, "4537", "Неизползван данъчен кредит").await?.id;
    let mut made = 0;
    let add = |name: &str, cat: &str, code: i32, extra: i32, rate: &str, cp: i32, vat: i32, proto: i32, kind: &str| -> Op {
        Op {
            name: name.to_string(),
            category: cat.to_string(),
            vat_code: code,
            extra_code: auto_extra(cat, code, extra),
            rate: rate.to_string(),
            cp,
            vat,
            protocol: proto,
            protocol_kind: kind.to_string(),
            protocol_scope: if proto == 1 { "Дневник покупки/продажби".to_string() } else { String::new() },
            oss_country: String::new(),
            oss_rate_kind: String::new(),
            oss_supply_kind: String::new(),
        }
    };
    let sup = "supplier";
    let cus = "customer";
    let list = vec![
        add("Не влиза в дневник (покупки)", sup, 0, 0, "0", a401, 0, 0, ""),
        add("Покупки 20% с пълен ДК", sup, 1, 0, "20", a401, a4531, 0, ""),
        add("Покупки 9% с пълен ДК", sup, 1, 0, "9", a401, a4531, 0, ""),
        add("Покупки 20% с частичен ДК", sup, 2, 0, "20", a401, a4537, 0, ""),
        add("Покупки 9% с частичен ДК", sup, 2, 0, "9", a401, a4537, 0, ""),
        add("ВОП", sup, 1, 0, "20", a401, a4531, 1, "ВОП"),
        add("Получена услуга ЕС", sup, 1, 0, "20", a401, a4531, 1, "Услуга"),
        add("Получена услуга от трети страни", sup, 1, 0, "20", a401, a4531, 1, "Услуга"),
        add("Покупки без ДДС", sup, 3, 0, "0", a401, 0, 0, ""),
        add("Покупки без право на ДК", sup, 4, 0, "0", a401, 0, 0, ""),
        add("Покупка като посредник в тристранна операция", sup, 5, 0, "0", a401, 0, 0, ""),
        add("Получени доставки по чл.163а, част 1", sup, 1, 20, "20", a401, a4531, 0, ""),
        add("Получени доставки по чл.163а, част 2", sup, 1, 21, "20", a401, a4531, 0, ""),
        add("Покупка за обща туристическа услуга", sup, 3, 31, "0", a401, 0, 0, ""),
        add("Покупка за обща туристическа услуга - извън ЕС", sup, 3, 32, "0", a401, 0, 0, ""),
        add("Покупка за обща туристическа услуга (не влиза в дневник)", sup, 0, 31, "0", a401, 0, 0, ""),
        add("Покупка за обща туристическа услуга - извън ЕС (не влиза в дневник)", sup, 0, 32, "0", a401, 0, 0, ""),
        add("Покупка за марж - без данъчен документ", sup, 0, 30, "0", a401, 0, 0, ""),
        add("Покупка за марж - фактура без ДДС", sup, 3, 30, "0", a401, 0, 0, ""),
        add("Не влиза в дневник (продажби)", cus, 0, 0, "0", a411, 0, 0, ""),
        add("Продажби 20%", cus, 1, 0, "20", a411, a4532, 0, ""),
        add("Продажби 9%", cus, 2, 0, "9", a411, a4532, 0, ""),
        add("Продажби по глава трета 0%", cus, 3, 0, "0", a411, 0, 0, ""),
        add("ВОД", cus, 4, 0, "0", a411, 0, 0, ""),
        add("Доставка на услуги по чл.21, ал.2", cus, 5, 0, "0", a411, 0, 0, ""),
        add("Доставки по чл.69, ал.2", cus, 6, 0, "0", a411, 0, 0, ""),
        add("Дистанционни продажби", cus, 7, 0, "20", a411, a4532, 0, ""),
        add("Освободени доставки", cus, 8, 0, "0", a411, 0, 0, ""),
        add("Доставки от посредник в тристранна операция", cus, 9, 0, "0", a411, 0, 0, ""),
        add("Доставки по чл.163а, част 1", cus, 1, 20, "20", a411, a4532, 0, ""),
        add("Доставки по чл.163а, част 2", cus, 1, 21, "20", a411, a4532, 0, ""),
        add("Продажба на обща туристическа услуга", cus, 1, 31, "0", a411, 0, 0, ""),
        add("Продажба по режим на маржа", cus, 1, 30, "0", a411, 0, 0, ""),
        add("Продажба по режим на маржа - износ (чл.146)", cus, 10, 30, "0", a411, 0, 0, ""),
    ];
    for o in &list {
        insert(st, company, o).await?;
        made += 1;
    }
    Ok(made)
}

pub async fn index(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    ensure_defaults(&st, company).await?;
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE company_id = {company} ORDER BY category, id")).await?;
    let items: Vec<Value> = rows.iter().map(op_json).collect();
    Ok(Json(json!({
        "items": items,
        "purchase_codes": PURCHASE_CODES,
        "sales_codes": SALES_CODES,
        "protocol_kinds": PROTOCOL_KINDS,
        "oss_enabled": oss::enabled(&st.db, company).await,
    })))
}

pub async fn create(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let obj = form::object(&body)?;
    let op = parse_op(&st, company, obj, None).await?;
    let id = insert(&st, company, &op).await?;
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE id = {id}")).await?;
    Ok((StatusCode::CREATED, Json(op_json(&rows[0]))))
}

pub async fn update(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE id = {id} AND company_id = {company}")).await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "ДДС операцията не е намерена"));
    };
    let current = op_json(row);
    let obj = form::object(&body)?;
    let is_oss = current["oss"].as_bool().unwrap_or(false);
    if is_oss {
        for k in ["vat_account_id", "rate", "oss_country", "oss_rate_kind", "oss_supply_kind", "vat_code", "extra_code", "category"] {
            if obj.contains_key(k) {
                let same = match k {
                    "vat_account_id" => form::i32_field(obj, k)?.unwrap_or(0) as i64 == current[k].as_i64().unwrap_or(0),
                    "rate" => text(obj, k) == current[k].as_str().unwrap_or(""),
                    _ => text(obj, k) == current[k].as_str().unwrap_or(""),
                };
                if !same {
                    return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "това е ДДС операция за OSS режим - държавата, ставката, видът ставка и видът доставка ѝ не се променят; за друга комбинация създайте нова операция"));
                }
            }
        }
    } else {
        for k in ["category", "vat_code", "extra_code"] {
            if obj.contains_key(k) {
                let same = match k {
                    "category" => text(obj, k) == current[k].as_str().unwrap_or(""),
                    _ => form::i32_field(obj, k)?.unwrap_or(-1) as i64 == current[k].as_i64().unwrap_or(-1),
                };
                if !same {
                    return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "след запис категорията, ставката и кодовете се заключват — създайте нова операция"));
                }
            }
        }
        if obj.contains_key("rate") && current["rate_locked"].as_bool().unwrap_or(false) && text(obj, "rate") != current["rate"].as_str().unwrap_or("") {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "ставката се определя от кода и е заключена"));
        }
    }
    let mut merged = current.clone();
    for (k, v) in obj {
        merged[k] = v.clone();
    }
    let merged_obj = merged.as_object().cloned().unwrap_or_default();
    let op = parse_op(&st, company, &merged_obj, Some(&current)).await?;
    invoice_read::exe(
        &st.db,
        &format!(
            "UPDATE vat_operations SET name = {}, counterpart_account_id = {}, vat_account_id = {}, protocol_117 = {}, protocol_kind = {}, protocol_scope = {}, rate = {} WHERE id = {id} AND company_id = {company}",
            lit(&op.name), op.cp, op.vat, op.protocol, lit(&op.protocol_kind), lit(&op.protocol_scope), lit(&op.rate)
        ),
    )
    .await?;
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE id = {id}")).await?;
    Ok(Json(op_json(&rows[0])))
}

pub async fn remove(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<StatusCode, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE id = {id} AND company_id = {company}")).await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "ДДС операцията не е намерена"));
    };
    let used = invoice_read::qry(&st.db, &format!("SELECT id FROM invoice_vat_operation WHERE operation_id = {id}")).await?;
    if !used.is_empty() {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("ДДС операцията ({}) се използва от други документи. Изтриването е невъзможно!", cell_str(row, 2))));
    }
    invoice_read::exe(&st.db, &format!("DELETE FROM vat_operations WHERE id = {id} AND company_id = {company}")).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn copy(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i32>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE id = {id} AND company_id = {company}")).await?;
    let Some(row) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "ДДС операцията не е намерена"));
    };
    let src = op_json(row);
    let mut obj = Map::new();
    for k in ["category", "vat_code", "extra_code", "rate", "counterpart_account_id", "vat_account_id", "protocol_117", "protocol_kind", "protocol_scope", "oss_country", "oss_rate_kind", "oss_supply_kind"] {
        obj.insert(k.to_string(), src[k].clone());
    }
    obj.insert("name".to_string(), json!(format!("{} (копие)", src["name"].as_str().unwrap_or(""))));
    let op = parse_op(&st, company, &obj, None).await?;
    let nid = insert(&st, company, &op).await?;
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE id = {nid}")).await?;
    Ok((StatusCode::CREATED, Json(op_json(&rows[0]))))
}
/// Операция по id (404, ако не е на фирмата).
pub(crate) async fn get(db: &Db, company: i32, id: i32) -> Result<Value, ApiError> {
    let rows = invoice_read::qry(db, &format!("{SEL} WHERE id = {id} AND company_id = {company}")).await?;
    let Some(r) = rows.first() else {
        return Err(api_err(StatusCode::NOT_FOUND, "ДДС операцията не е намерена"));
    };
    Ok(op_json(r))
}

/// Стандартните операции по ставка от настройките на фирмата.
pub(crate) async fn defaults_map(db: &Db, company: i32) -> Map<String, Value> {
    let rows = invoice_read::qry(db, &format!("SELECT settings FROM companies WHERE id = {company}"))
        .await
        .unwrap_or_default();
    let raw = rows.first().map(|r| cell_str(r, 0)).unwrap_or_default();
    serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v.get("vat_operation_defaults").cloned())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn rate_key(rate: &str) -> String {
    let v = crate::dec::or0(rate);
    crate::dec::text(v, 2).trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Избор на операция за ред: изрична → от документа → стандартна по ставка →
/// първата съвпадаща по категория и ставка. Не се предлагат операции без
/// сметка за контрагента и операции с ненулева ставка без ДДС сметка.
pub(crate) async fn pick(st: &AppState, company: i32, direction: &str, rate: &str, explicit: i32, header: i32) -> Result<i32, ApiError> {
    let category = if direction == "in" { "supplier" } else { "customer" };
    let want = rate_key(rate);
    let usable = |o: &Value| -> bool {
        o["category"].as_str() == Some(category)
            && o["counterpart_account_id"].as_i64().unwrap_or(0) > 0
            && (crate::dec::or0(o["rate"].as_str().unwrap_or("0")) == 0 || o["vat_account_id"].as_i64().unwrap_or(0) > 0)
    };
    for id in [explicit, header] {
        if id <= 0 {
            continue;
        }
        let o = get(&st.db, company, id).await?;
        if !usable(&o) {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("ДДС операция „{}“ няма сметка за контрагента или ДДС сметка", o["name"].as_str().unwrap_or(""))));
        }
        if o["rate_locked"].as_bool().unwrap_or(false) && rate_key(o["rate"].as_str().unwrap_or("0")) != want {
            return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("ДДС операция „{}“ е за ставка {}%, а редът е {}%", o["name"].as_str().unwrap_or(""), o["rate"].as_str().unwrap_or("0"), want)));
        }
        return Ok(id);
    }
    let defs = defaults_map(&st.db, company).await;
    if let Some(v) = defs.get(&want).and_then(|v| v.as_i64()) {
        if v > 0 {
            let o = get(&st.db, company, v as i32).await?;
            if usable(&o) {
                return Ok(v as i32);
            }
        }
    }
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE company_id = {company} AND category = {} ORDER BY id", lit(category))).await?;
    for r in &rows {
        let o = op_json(r);
        if usable(&o) && rate_key(o["rate"].as_str().unwrap_or("0")) == want && o["extra_code"].as_i64().unwrap_or(0) == 0 {
            return Ok(o["id"].as_i64().unwrap_or(0) as i32);
        }
    }
    Ok(0)
}

pub(crate) async fn save_link(db: &Db, invoice_id: i32, operation_id: i32) -> Result<(), ApiError> {
    invoice_read::exe(db, &format!("DELETE FROM invoice_vat_operation WHERE id = {invoice_id}")).await?;
    if operation_id > 0 {
        invoice_read::exe(db, &format!("INSERT INTO invoice_vat_operation (id, operation_id) VALUES ({invoice_id}, {operation_id})")).await?;
    }
    Ok(())
}

pub(crate) async fn save_line_link(db: &Db, line_id: i32, operation_id: i32) -> Result<(), ApiError> {
    invoice_read::exe(db, &format!("DELETE FROM invoice_line_vat_operation WHERE id = {line_id}")).await?;
    if operation_id > 0 {
        invoice_read::exe(db, &format!("INSERT INTO invoice_line_vat_operation (id, operation_id) VALUES ({line_id}, {operation_id})")).await?;
    }
    Ok(())
}

pub(crate) async fn line_operation(db: &Db, line_id: i32) -> i32 {
    invoice_read::qry(db, &format!("SELECT operation_id FROM invoice_line_vat_operation WHERE id = {line_id}"))
        .await
        .ok()
        .and_then(|r| r.first().map(|x| cell_i32_at(x, 0)))
        .unwrap_or(0)
}

pub(crate) async fn invoice_operation(db: &Db, invoice_id: i32) -> i32 {
    invoice_read::qry(db, &format!("SELECT operation_id FROM invoice_vat_operation WHERE id = {invoice_id}"))
        .await
        .ok()
        .and_then(|r| r.first().map(|x| cell_i32_at(x, 0)))
        .unwrap_or(0)
}

/// Марж режимът, разпознат от операцията (белег 30).
pub(crate) fn margin_kind_of(op: &Value) -> &'static str {
    if op["extra_code"].as_i64() != Some(30) {
        return "";
    }
    let code = op["vat_code"].as_i64().unwrap_or(-1);
    if op["category"].as_str() == Some("supplier") {
        match code {
            0 => "purchase_no_doc",
            3 => "purchase_invoice",
            _ => "",
        }
    } else {
        match code {
            1 => "sale",
            10 => "sale_export",
            _ => "",
        }
    }
}

/// OSS маркировката, разпозната от операцията (белег 33).
pub(crate) fn oss_mark_of(op: &Value) -> Option<crate::oss_invoice::Mark> {
    if op["extra_code"].as_i64() != Some(33) {
        return None;
    }
    Some(crate::oss_invoice::Mark {
        country: op["oss_country"].as_str().unwrap_or("").to_string(),
        supply_kind: op["oss_supply_kind"].as_str().unwrap_or("goods").to_string(),
        rate_kind: op["oss_rate_kind"].as_str().unwrap_or("standard").to_string(),
        quarter: String::new(),
    })
}

/// Специалните режими се разпознават от операциите на редовете.
pub(crate) async fn apply_regimes(st: &AppState, company: i32, head: &mut crate::invoices::Head, lines: &[crate::invoice_lines::NewLine]) -> Result<(), ApiError> {
    let op_id = lines.first().map(|l| l.vat_operation_id).unwrap_or(0);
    let op_id = if op_id > 0 { op_id } else { head.vat_operation_id };
    if op_id <= 0 {
        return Ok(());
    }
    let op = get(&st.db, company, op_id).await?;
    if head.margin_kind.trim().is_empty() {
        let k = margin_kind_of(&op);
        if !k.is_empty() {
            head.margin_kind = k.to_string();
        }
    }
    if !head.oss.is_oss() {
        if let Some(m) = oss_mark_of(&op) {
            head.oss = m;
        }
    }
    Ok(())
}

/// Операции, които използват сметката (за контрагента или за ДДС).
pub(crate) async fn account_usage(db: &Db, company: i32, account_id: i32) -> Result<Vec<String>, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT name FROM vat_operations WHERE company_id = {company} AND (counterpart_account_id = {account_id} OR vat_account_id = {account_id}) ORDER BY id"
        ),
    )
    .await?;
    Ok(rows.iter().map(|r| cell_str(r, 0)).collect())
}

/// Масова редакция: сменят се само двете сметки (напр. при ново разделяне на 453).
/// OSS операциите не позволяват смяна на ДДС сметката.
pub async fn mass_accounts(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let company = active_or_one(&st, &auth_sub(&st, &headers)?).await?;
    let obj = form::object(&body)?;
    let cp = form::i32_field(obj, "counterpart_account_id")?.unwrap_or(0);
    let vat = form::i32_field(obj, "vat_account_id")?.unwrap_or(0);
    if cp <= 0 && vat <= 0 {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "подайте поне една сметка за смяна"));
    }
    if cp > 0 {
        check_account_group(&st.db, company, cp, true).await?;
    }
    if vat > 0 {
        check_account_group(&st.db, company, vat, false).await?;
    }
    let category = text(obj, "category");
    let ids: Vec<i32> = obj
        .get("ids")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_i64().map(|x| x as i32)).collect())
        .unwrap_or_default();
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE company_id = {company} ORDER BY id")).await?;
    let mut targets = Vec::new();
    for r in &rows {
        let o = op_json(r);
        let id = o["id"].as_i64().unwrap_or(0) as i32;
        if !ids.is_empty() && !ids.contains(&id) {
            continue;
        }
        if !category.is_empty() && o["category"].as_str() != Some(category.as_str()) {
            continue;
        }
        if vat > 0 && o["oss"].as_bool().unwrap_or(false) {
            return Err(api_err(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("това е ДДС операция за OSS режим („{}“) - държавата, ставката, видът ставка и видът доставка ѝ не се променят; за друга комбинация създайте нова операция", o["name"].as_str().unwrap_or("")),
            ));
        }
        targets.push(id);
    }
    if targets.is_empty() {
        return Err(api_err(StatusCode::NOT_FOUND, "няма операции за масова редакция"));
    }
    let mut updated = 0;
    for id in targets {
        let mut sets = Vec::new();
        if cp > 0 {
            sets.push(format!("counterpart_account_id = {cp}"));
        }
        if vat > 0 {
            sets.push(format!("vat_account_id = {vat}"));
        }
        invoice_read::exe(&st.db, &format!("UPDATE vat_operations SET {} WHERE id = {id} AND company_id = {company}", sets.join(", "))).await?;
        updated += 1;
    }
    Ok(Json(json!({ "updated": updated })))
}

async fn software_of(db: &Db, id: i32) -> Result<(String, String), ApiError> {
    let rows = invoice_read::qry(db, &format!("SELECT software_company_name, software_id FROM companies WHERE id = {id}")).await?;
    Ok(rows.first().map(|x| (cell_str(x, 0), cell_str(x, 1))).unwrap_or_default())
}

async fn translate_account(db: &Db, target_company: i32, acc_id: i64) -> Result<i32, ApiError> {
    if acc_id <= 0 {
        return Ok(0);
    }
    let num = invoice_read::qry(db, &format!("SELECT number FROM accounts WHERE id = {acc_id}"))
        .await?
        .first()
        .map(|x| cell_str(x, 0))
        .unwrap_or_default();
    if num.is_empty() {
        return Ok(0);
    }
    Ok(account_by_number(db, target_company, &num).await)
}

/// „Копирай настройките от друга фирма“: операциите се прехвърлят със сметките,
/// преведени по номер към сметкоплана на целевата фирма. Липсваща сметка остава
/// празна и се съобщава. Не се копира между фирми с различен счетоводен софтуер.
pub async fn copy_from(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let sub = auth_sub(&st, &headers)?;
    let company = active_or_one(&st, &sub).await?;
    let obj = form::object(&body)?;
    let source = form::i32_field(obj, "source_company_id")?.unwrap_or(0);
    if source <= 0 || source == company {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "source_company_id трябва да е друга фирма"));
    }
    if !crate::companies::can_access(&st.db, &sub, source).await? {
        return Err(api_err(StatusCode::NOT_FOUND, "фирмата източник не е намерена"));
    }
    let (t_name, t_id) = software_of(&st.db, company).await?;
    let (s_name, s_id) = software_of(&st.db, source).await?;
    if t_name != s_name || t_id != s_id {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "операции не се копират между фирми с различен счетоводен софтуер"));
    }
    let rows = invoice_read::qry(&st.db, &format!("{SEL} WHERE company_id = {source} ORDER BY id")).await?;
    let mut copied = 0;
    let mut skipped = 0;
    let mut missing: Vec<String> = Vec::new();
    for r in &rows {
        let o = op_json(r);
        let name = o["name"].as_str().unwrap_or("").to_string();
        let category = o["category"].as_str().unwrap_or("").to_string();
        let dup = invoice_read::qry(
            &st.db,
            &format!("SELECT id FROM vat_operations WHERE company_id = {company} AND category = {} AND name = {}", lit(&category), lit(&name)),
        )
        .await?;
        if !dup.is_empty() {
            skipped += 1;
            continue;
        }
        let cp = translate_account(&st.db, company, o["counterpart_account_id"].as_i64().unwrap_or(0)).await?;
        let vat = translate_account(&st.db, company, o["vat_account_id"].as_i64().unwrap_or(0)).await?;
        if cp <= 0 {
            missing.push(format!("{}: сметка за контрагента", name));
        }
        if crate::dec::or0(o["rate"].as_str().unwrap_or("0")) > 0 && vat <= 0 {
            missing.push(format!("{}: ДДС сметка", name));
        }
        let op = Op {
            name,
            category,
            vat_code: o["vat_code"].as_i64().unwrap_or(0) as i32,
            extra_code: o["extra_code"].as_i64().unwrap_or(0) as i32,
            rate: o["rate"].as_str().unwrap_or("0").to_string(),
            cp,
            vat,
            protocol: o["protocol_117"].as_i64().unwrap_or(0) as i32,
            protocol_kind: o["protocol_kind"].as_str().unwrap_or("").to_string(),
            protocol_scope: o["protocol_scope"].as_str().unwrap_or("").to_string(),
            oss_country: o["oss_country"].as_str().unwrap_or("").to_string(),
            oss_rate_kind: o["oss_rate_kind"].as_str().unwrap_or("").to_string(),
            oss_supply_kind: o["oss_supply_kind"].as_str().unwrap_or("").to_string(),
        };
        insert(&st, company, &op).await?;
        copied += 1;
    }
    Ok(Json(json!({ "copied": copied, "skipped": skipped, "missing_accounts": missing })))
}
