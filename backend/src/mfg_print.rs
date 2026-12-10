//! Протокол за производство / комплектоване: фирма с ЕИК, продукти,
//! количества, склад, себестойност, вложени материали и корекции спрямо
//! рецептата. Съставил и управител отдолу.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use serde_json::Value;

use crate::db::cell_str;
use crate::form::{active_or_one, auth_sub};
use crate::invoice_read;
use crate::print_load;
use crate::print_sheet::{self, Block};
use crate::{api_err, companies, mfg, AppState, ApiError};

#[derive(Deserialize)]
pub struct Q {
    pub format: Option<String>,
}

pub async fn print(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i32>,
    Query(q): Query<Q>,
) -> Result<Response, ApiError> {
    let format = q.format.as_deref().unwrap_or("").trim();
    let format = if format.is_empty() { "pdf" } else { format };
    if !matches!(format, "pdf" | "docx" | "odt") {
        return Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "format трябва да е pdf/docx/odt"));
    }
    let sub = auth_sub(&st, &headers)?;
    let company = active_or_one(&st, &sub).await?;
    let Json(order) = mfg::show(State(st.clone()), headers.clone(), Path(id)).await?;
    let firm = companies::json_by_id(&st.db, company).await?.unwrap_or(Value::Null);
    let loc = invoice_read::qry(
        &st.db,
        &format!(
            "SELECT name FROM company_locations WHERE id = {} AND company_id = {company}",
            order["location_id"].as_i64().unwrap_or(0)
        ),
    )
    .await?;
    let loc_name = loc.first().map(|r| cell_str(r, 0)).unwrap_or_default();
    let kitting = order["kind"].as_str().unwrap_or("production") != "production";
    let mut blocks = Vec::new();
    let firm_name = print_load::field(&firm, "name");
    let eik = print_load::field(&firm, "eik");
    blocks.push(Block::Head(format!("{firm_name} · ЕИК {eik}")));
    blocks.push(Block::Head(if kitting { "ПРОТОКОЛ ЗА КОМПЛЕКТОВАНЕ".into() } else { "ПРОТОКОЛ ЗА ПРОИЗВОДСТВО".into() }));
    blocks.push(Block::Line(format!(
        "№ {} · дата {}",
        print_load::field(&order, "number"),
        print_load::field(&order, "order_date")
    )));
    blocks.push(Block::Line(format!("Склад / обект: {loc_name}")));
    let empty = Vec::new();
    let groups = order["products"].as_array().unwrap_or(&empty);
    let lines = order["lines"].as_array().unwrap_or(&empty);
    let mut prods = vec![vec!["Продукт".into(), "К-во".into(), "Ед. себестойност".into(), "Себестойност".into()]];
    let mut mats = vec![vec!["Продукт".into(), "Материал".into(), "Норма".into(), "Вложено".into(), "Ед. цена".into(), "Сума".into()]];
    let mut corr = vec![vec!["Материал".into(), "Норма".into(), "Вложено".into(), "Разлика".into()]];
    let mut has_corr = false;
    for g in groups {
        let gid = g["id"].as_i64().unwrap_or(0);
        let pname = product_label(&st, company, g["product_id"].as_i64().unwrap_or(0) as i32).await;
        let mut gsum = 0i128;
        for l in lines.iter().filter(|l| l["order_product_id"].as_i64() == Some(gid)) {
            gsum = crate::dec::add(gsum, crate::dec::or0(&print_load::field(l, "amount"))).unwrap_or(gsum);
            let removed = l["removed"].as_i64().unwrap_or(0) != 0;
            let mark = if removed {
                " (махнат)"
            } else if l["added"].as_i64().unwrap_or(0) != 0 {
                " (добавен)"
            } else {
                ""
            };
            mats.push(vec![
                pname.clone(),
                format!("{}{}", print_load::field(l, "product_name"), mark),
                print_load::field(l, "recipe_quantity"),
                print_load::field(l, "quantity"),
                print_load::field(l, "unit_cost"),
                print_load::field(l, "amount"),
            ]);
            let norm = crate::dec::or0(&print_load::field(l, "recipe_quantity"));
            let act = crate::dec::or0(&print_load::field(l, "quantity"));
            if norm > 0 && norm != act && !removed {
                has_corr = true;
                corr.push(vec![
                    print_load::field(l, "product_name"),
                    print_load::field(l, "recipe_quantity"),
                    print_load::field(l, "quantity"),
                    crate::dec::qty(crate::dec::sub(act, norm).unwrap_or(0)),
                ]);
            }
        }
        let qty = crate::dec::or0(&print_load::field(g, "quantity"));
        let unit = if qty > 0 { crate::dec::text(crate::dec::div(gsum, qty).unwrap_or(0), 6) } else { "0.000000".into() };
        prods.push(vec![pname, print_load::field(g, "quantity"), unit, crate::dec::money(gsum)]);
    }
    blocks.push(Block::Table(prods));
    blocks.push(Block::Head("Вложени материали".into()));
    blocks.push(Block::Table(mats));
    if has_corr {
        blocks.push(Block::Head("Корекции спрямо рецептата".into()));
        blocks.push(Block::Table(corr));
    }
    blocks.push(Block::Totals(vec![vec!["Себестойност общо".into(), print_load::field(&order, "material_cost")]]));
    let mut signer = String::new();
    if let Some(hist) = order["audit_history"].as_array() {
        for h in hist {
            if h["action"].as_str() == Some("create") {
                signer = h["user_name"].as_str().unwrap_or("").to_string();
                break;
            }
        }
    }
    blocks.push(Block::Line(format!("Съставил: {signer}")));
    let mol = print_load::field(&firm, "mol");
    let manager = if mol.trim().is_empty() { print_load::field(&firm, "manager_name") } else { mol };
    blocks.push(Block::Line(format!("Управител: {manager}")));
    let bytes = print_sheet::render(&blocks, format)?;
    let number = print_load::field(&order, "number");
    let filename = format!("protokol-{}.{}", print_sheet::safe_name(&number), format);
    Ok(print_sheet::attachment(bytes, print_sheet::mime(format), &filename))
}

async fn product_label(st: &AppState, company: i32, id: i32) -> String {
    let rows = invoice_read::qry(
        &st.db,
        &format!("SELECT code, name FROM products WHERE id = {id} AND company_id = {company}"),
    )
    .await
    .unwrap_or_default();
    match rows.first() {
        Some(r) => format!("{} {}", cell_str(r, 0), cell_str(r, 1)).trim().to_string(),
        None => format!("#{id}"),
    }
}