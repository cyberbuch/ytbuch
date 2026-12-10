//! OSS маркировка на фактура/известие (допълнителна операция „33 – OSS режим
//! в Съюза“): държава по потребление, вид доставка, вид ставка и тримесечие,
//! което се коригира. ДДС отива по 4534, а фактурата не влиза отделно в
//! дневника за продажбите — декларира се с месечния документ вид 81.

use serde_json::{json, Map, Value};

use crate::db::{cell_str, lit, Db};
use crate::dec;
use crate::invoice_money;
use crate::invoice_read;
use crate::oss_rates;
use crate::{api_err, ApiError};
use axum::http::StatusCode;

#[derive(Clone, Default)]
pub(crate) struct Mark {
    pub country: String,
    pub supply_kind: String,
    pub rate_kind: String,
    /// Тримесечие, което се коригира (напр. „2031-Q3“); празно = текущото.
    pub quarter: String,
}

impl Mark {
    pub(crate) fn is_oss(&self) -> bool {
        !self.country.trim().is_empty()
    }
    pub(crate) fn json(&self) -> Value {
        json!({
            "oss_country": self.country,
            "oss_supply_kind": self.supply_kind,
            "oss_rate_kind": self.rate_kind,
            "oss_quarter": self.quarter,
        })
    }
}

pub(crate) async fn load(db: &Db, id: i32) -> Result<Mark, ApiError> {
    let rows = invoice_read::qry(db, &format!("SELECT country, supply_kind, rate_kind, quarter FROM invoice_oss WHERE id = {id}")).await?;
    Ok(rows.first().map(|r| Mark {
        country: cell_str(r, 0),
        supply_kind: cell_str(r, 1),
        rate_kind: cell_str(r, 2),
        quarter: cell_str(r, 3),
    }).unwrap_or_default())
}

pub(crate) async fn save(db: &Db, id: i32, m: &Mark) -> Result<(), ApiError> {
    invoice_read::exe(db, &format!("DELETE FROM invoice_oss WHERE id = {id}")).await?;
    if !m.is_oss() {
        return Ok(());
    }
    invoice_read::exe(
        db,
        &format!(
            "INSERT INTO invoice_oss (id, country, supply_kind, rate_kind, quarter) VALUES ({id}, {}, {}, {}, {})",
            lit(&m.country), lit(&m.supply_kind), lit(&m.rate_kind), lit(&m.quarter)
        ),
    )
    .await
}

pub(crate) fn from_obj(obj: &Map<String, Value>) -> Mark {
    let t = |k: &str| obj.get(k).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    Mark {
        country: t("oss_country").to_ascii_uppercase(),
        supply_kind: {
            let s = t("oss_supply_kind");
            if s.is_empty() { "goods".to_string() } else { s }
        },
        rate_kind: {
            let s = t("oss_rate_kind");
            if s.is_empty() { "standard".to_string() } else { s }
        },
        quarter: t("oss_quarter"),
    }
}

/// Проверка на OSS маркировката: режимът трябва да е включен, държавата от ЕС,
/// услугите за Северна Ирландия са забранени. Знакът на известието се поправя
/// от parse_lines (кредитното винаги е с минус — червено сторно).
pub(crate) fn check(enabled: bool, direction: &str, m: &Mark, lines: Option<&[crate::invoice_lines::NewLine]>) -> Result<(), ApiError> {
    if !m.is_oss() {
        return Ok(());
    }
    if !enabled {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS режимът в Съюза не е включен в настройките на фирмата"));
    }
    if direction != "out" {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS продажбите са във фактури продажба"));
    }
    let Some(co) = oss_rates::find(&m.country) else {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, format!("непозната държава за OSS „{}“", m.country)));
    };
    if co.goods_only && m.supply_kind == "services" {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "за Северна Ирландия се отчитат само стоки"));
    }
    if m.supply_kind != "goods" && m.supply_kind != "services" {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "видът доставка е стоки или услуги"));
    }
    if m.rate_kind != "standard" && m.rate_kind != "reduced" {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "видът ставка е стандартна или намалена"));
    }
    if let Some(ls) = lines {
        for l in ls {
            let rate = invoice_money::cents(&l.vat_rate).unwrap_or(0);
            if rate <= 0 {
                return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "OSS фактурата се издава с чуждата ставка (положителна)"));
            }
        }
    }
    Ok(())
}

/// Основата на OSS фактурите за ДДС месеца (известията с обратен знак).
pub(crate) async fn month_base(db: &Db, company: i32, month: &str) -> Result<i128, ApiError> {
    let rows = invoice_read::qry(
        db,
        &format!(
            "SELECT i.document_type, l.net_amount FROM invoices i, invoice_oss o, invoice_extra e, invoice_lines l \
             WHERE i.id = o.id AND i.id = e.id AND l.invoice_id = i.id AND i.company_id = {company} \
             AND i.status = 'posted' AND i.direction = 'out' AND e.accounting_month = {}",
            lit(month)
        ),
    )
    .await?;
    let mut sum = 0i128;
    for r in &rows {
        let signed = invoice_money::amount_for_doc(&cell_str(r, 0), &cell_str(r, 1));
        sum += dec::or0(&signed);
    }
    Ok(sum)
}
