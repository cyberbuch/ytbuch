//! Осчетоводяване след преизчисление: маха стария себестойностен ред от
//! фактурата и презаписва записите на производство и ръчно изписване.

use std::collections::{HashMap, HashSet};

use crate::db::{cell_i32_at, cell_str, lit, Db};
use crate::dec::{self, money};
use crate::invoice_read;
use crate::posting::{self, Side};
use crate::stock_replay::{Books, CostRow, Meta};
use crate::stock_rules::{self, pair, Rule};
use crate::ApiError;

pub(crate) async fn strip_legacy(db: &Db, company: i32) -> Result<(), ApiError> {
    let entries = invoice_read::qry(
        db,
        &format!(
            "SELECT e.id FROM journal_entries e, invoices i WHERE e.document_id = i.id AND e.company_id = {company} \
             AND i.company_id = {company} AND i.direction = 'out' AND i.status = 'posted' \
             AND (i.document_type = '01' OR i.document_type = '11') \
             AND (e.document_type = '01' OR e.document_type = '11')"
        ),
    )
    .await?;
    for e in &entries {
        let id = cell_i32_at(e, 0);
        let lines = invoice_read::qry(
            db,
            &format!("SELECT id, account_id, direction, amount, vat_amount FROM journal_lines WHERE entry_id = {id}"),
        )
        .await?;
        let mut debit_acc = HashSet::new();
        let mut credit_acc = HashSet::new();
        for line in &lines {
            if cell_str(line, 2) == "credit" {
                credit_acc.insert(cell_i32_at(line, 1));
            } else {
                debit_acc.insert(cell_i32_at(line, 1));
            }
        }
        let dual: HashSet<i32> = debit_acc.intersection(&credit_acc).copied().collect();
        let mut drop_amt = Vec::new();
        let mut drop_id = Vec::new();
        for line in &lines {
            if cell_str(line, 2) == "debit" && dual.contains(&cell_i32_at(line, 1)) {
                drop_amt.push(dec::or0(&cell_str(line, 3)));
                drop_id.push(cell_i32_at(line, 0));
            }
        }
        for line in &lines {
            if cell_str(line, 2) != "credit" || dual.contains(&cell_i32_at(line, 1)) || dec::or0(&cell_str(line, 4)) != 0 {
                continue;
            }
            let amt = dec::or0(&cell_str(line, 3));
            if let Some(pos) = drop_amt.iter().position(|a| *a == amt) {
                drop_amt.remove(pos);
                drop_id.push(cell_i32_at(line, 0));
            }
        }
        for lid in drop_id {
            invoice_read::exe(db, &format!("DELETE FROM journal_lines WHERE id = {lid}")).await?;
        }
    }
    Ok(())
}

pub(crate) async fn rewrite(db: &Db, company: i32, products: &HashMap<i32, Meta>, books: &Books, warnings: &mut Vec<String>) -> Result<(), ApiError> {
    let rules = stock_rules::load(db, company).await?;
    rewrite_production(db, company, products, &rules, books, warnings).await?;
    rewrite_material(db, company, &rules, books, warnings).await?;
    Ok(())
}

async fn rewrite_production(db: &Db, company: i32, products: &HashMap<i32, Meta>, rules: &[Rule], books: &Books, warnings: &mut Vec<String>) -> Result<(), ApiError> {
    let mut order_ids: Vec<i32> = Vec::new();
    for p in &books.prods {
        if !order_ids.contains(&p.order_id) {
            order_ids.push(p.order_id);
        }
    }
    for oid in order_ids {
        let rows: Vec<&crate::stock_replay::ProdRow> = books.prods.iter().filter(|p| p.order_id == oid).collect();
        let Some(first) = rows.first() else { continue };
        let number = first.number.clone();
        let date = first.date.clone();
        let mut ok = true;
        let mut sides = Vec::new();
        let mut total = 0i128;
        let mut group_costs: Vec<(i32, Vec<CostRow>)> = Vec::new();
        for order in &rows {
            let Some(out) = products.get(&order.output_id) else { continue };
            let kitting = order.kind != "production";
            let rule = if order.kind == "kit_goods" {
                stock_rules::pair(rules, "goods", out.inventory, out.revenue)
            } else {
                stock_rules::pair(rules, "production", out.inventory, out.revenue)
            };
            let Some(rule) = rule else {
                warnings.push(format!("няма правило за изходния артикул {}", out.name));
                ok = false;
                break;
            };
            if !kitting && rule.clearing_account_id <= 0 {
                warnings.push(format!("правилото за продукция няма междинна сметка ({})", out.name));
                ok = false;
                break;
            }
            let out_inv = posting::by_id(db, company, out.inventory).await?;
            let clearing = if kitting { None } else { Some(posting::by_id(db, company, rule.clearing_account_id).await?) };
            let mut mat_total = 0i128;
            let mut by_expense: Vec<(i32, i128)> = Vec::new();
            let costs: Vec<CostRow> = books.made.iter().filter(|c| c.doc == order.id).cloned().collect();
            for cost in &costs {
                let Some(mat) = products.get(&cost.product) else { continue };
                if cost.cost == 0 {
                    continue;
                }
                let mat_rule = stock_rules::material_inventory(rules, mat.inventory);
                let semi = pair(rules, "production", mat.inventory, mat.revenue).is_some();
                let goods = pair(rules, "goods", mat.inventory, mat.revenue).is_some();
                let expense = if kitting { None } else { mat_rule.filter(|r| r.offset_account_id > 0) };
                let known = if kitting { mat_rule.is_some() || semi || goods } else { mat_rule.is_some() || semi };
                if !known {
                    warnings.push(format!("няма правило за съставка за {}", mat.name));
                    ok = false;
                    break;
                }
                if !kitting && mat_rule.is_some() && expense.is_none() {
                    warnings.push(format!("правилото за материал няма разходна сметка ({})", mat.name));
                    ok = false;
                    break;
                }
                total = dec::add(total, cost.cost).unwrap_or(total);
                let inv = posting::by_id(db, company, mat.inventory).await?;
                if let Some(mr) = expense {
                    let exp_id = if order.writeoff_account_id > 0 { order.writeoff_account_id } else { mr.offset_account_id };
                    let expense = posting::by_id(db, company, exp_id).await?;
                    sides.push(Side { account: expense.clone(), direction: "debit", amount: money(cost.cost) });
                    sides.push(Side { account: inv, direction: "credit", amount: money(cost.cost) });
                    mat_total = dec::add(mat_total, cost.cost).unwrap_or(mat_total);
                    match by_expense.iter_mut().find(|(id, _)| *id == expense.id) {
                        Some((_, sum)) => *sum = dec::add(*sum, cost.cost).unwrap_or(*sum),
                        None => by_expense.push((expense.id, cost.cost)),
                    }
                } else {
                    // полуфабрикат или комплектоване: директно между складовете
                    sides.push(Side { account: out_inv.clone(), direction: "debit", amount: money(cost.cost) });
                    sides.push(Side { account: inv, direction: "credit", amount: money(cost.cost) });
                }
            }
            if !ok {
                break;
            }
            if let Some(clearing) = &clearing {
                for (expense_id, sum) in &by_expense {
                    let expense = posting::by_id(db, company, *expense_id).await?;
                    sides.push(Side { account: clearing.clone(), direction: "debit", amount: money(*sum) });
                    sides.push(Side { account: expense, direction: "credit", amount: money(*sum) });
                }
                if mat_total != 0 {
                    sides.push(Side { account: out_inv.clone(), direction: "debit", amount: money(mat_total) });
                    sides.push(Side { account: clearing.clone(), direction: "credit", amount: money(mat_total) });
                }
            }
            group_costs.push((order.id, costs));
        }
        if !ok {
            continue;
        }
        let entry = write_chunked(db, company, "production", oid, &number, &date, &format!("Производство {number}"), &sides).await?;
        for (gid, costs) in &group_costs {
            let refs: Vec<&CostRow> = costs.iter().collect();
            store_prod_lines(db, *gid, &refs).await?;
        }
        invoice_read::exe(
            db,
            &format!(
                "UPDATE production_orders SET material_cost = {}, journal_entry_id = {entry} WHERE id = {oid}",
                lit(&money(total))
            ),
        )
        .await?;
    }
    Ok(())
}

async fn store_prod_lines(db: &Db, group: i32, costs: &[&CostRow]) -> Result<(), ApiError> {
    let lines = invoice_read::qry(
        db,
        &format!("SELECT id, product_id FROM production_order_lines WHERE order_product_id = {group} ORDER BY id"),
    )
    .await?;
    let mut left: Vec<CostRow> = costs.iter().map(|c| CostRow { doc: c.doc, product: c.product, qty: c.qty, cost: c.cost }).collect();
    for line in &lines {
        let id = cell_i32_at(line, 0);
        let pid = cell_i32_at(line, 1);
        let pos = left.iter().position(|c| c.product == pid);
        let (unit, amount) = if let Some(pos) = pos {
            let c = left.remove(pos);
            let unit = if c.qty > 0 { dec::text(dec::div(c.cost, c.qty).unwrap_or(0), 6) } else { "0.000000".into() };
            (unit, money(c.cost))
        } else {
            ("0.000000".into(), "0.00".into())
        };
        invoice_read::exe(
            db,
            &format!("UPDATE production_order_lines SET unit_cost = {}, amount = {} WHERE id = {id}", lit(&unit), lit(&amount)),
        )
        .await?;
    }
    Ok(())
}

async fn rewrite_material(db: &Db, company: i32, rules: &[Rule], books: &Books, warnings: &mut Vec<String>) -> Result<(), ApiError> {
    for doc in &books.uses {
        let lines = invoice_read::qry(
            db,
            &format!(
                "SELECT id, product_id, account_id, inventory_account_id, quantity FROM material_issue_lines WHERE doc_id = {} ORDER BY line_no, id",
                doc.id
            ),
        )
        .await?;
        let mut left: Vec<CostRow> = books.spent.iter().filter(|c| c.doc == doc.id).cloned().collect();
        let mut sides = Vec::new();
        let mut updates = Vec::new();
        let mut skip = false;
        for line in &lines {
            let id = cell_i32_at(line, 0);
            let pid = cell_i32_at(line, 1);
            let debit = cell_i32_at(line, 2);
            let credit = cell_i32_at(line, 3);
            if !stock_rules::material_line_allowed(db, company, rules, pid, credit, debit).await? {
                warnings.push(format!("няма правило за материал по документ {}", doc.number));
                skip = true;
                break;
            }
            let pos = left.iter().position(|c| c.product == pid);
            let cost = if let Some(pos) = pos { left.remove(pos).cost } else { 0 };
            let q = dec::or0(&cell_str(line, 4));
            let unit = if q > 0 { dec::text(dec::div(cost, q).unwrap_or(0), 6) } else { "0.000000".into() };
            updates.push((id, unit, money(cost)));
            if cost != 0 {
                sides.push(Side { account: posting::by_id(db, company, debit).await?, direction: "debit", amount: money(cost) });
                sides.push(Side { account: posting::by_id(db, company, credit).await?, direction: "credit", amount: money(cost) });
            }
        }
        if skip {
            continue;
        }
        let entry = write_fresh(db, company, "material_issue", doc.id, &doc.number, &doc.date, &format!("Изписване {}", doc.number), &sides).await?;
        for (id, unit, amount) in updates {
            invoice_read::exe(
                db,
                &format!("UPDATE material_issue_lines SET unit_cost = {}, amount = {} WHERE id = {id}", lit(&unit), lit(&amount)),
            )
            .await?;
        }
        invoice_read::exe(
            db,
            &format!("UPDATE material_issues SET journal_entry_id = {entry} WHERE id = {}", doc.id),
        )
        .await?;
    }
    Ok(())
}

/// Трие всички записи на документа (тип + id) — и при няколко документа.
pub(crate) async fn wipe_doc(db: &Db, company: i32, doc_type: &str, doc_id: i32) -> Result<(), ApiError> {
    let old = invoice_read::qry(
        db,
        &format!(
            "SELECT id FROM journal_entries WHERE company_id = {company} AND document_type = {} AND document_id = {doc_id}",
            lit(doc_type)
        ),
    )
    .await?;
    for row in &old {
        invoice_read::wipe_journal(db, cell_i32_at(row, 0)).await?;
    }
    Ok(())
}

/// Над 200 реда статиите се разделят на няколко документа с /2, /3 …
pub(crate) async fn write_chunked(db: &Db, company: i32, doc_type: &str, doc_id: i32, number: &str, date: &str, desc: &str, sides: &[Side]) -> Result<i32, ApiError> {
    wipe_doc(db, company, doc_type, doc_id).await?;
    let mut first = 0;
    for (i, chunk) in sides.chunks(200).enumerate() {
        let no = if i == 0 { number.to_string() } else { format!("{number}/{}", i + 1) };
        let id = posting::write_entry(db, company, date, doc_type, doc_id, &no, desc, 0, "", &posting::month_of(date), chunk).await?;
        if i == 0 {
            first = id;
        }
    }
    Ok(first)
}

async fn write_fresh(db: &Db, company: i32, doc_type: &str, doc_id: i32, number: &str, date: &str, desc: &str, sides: &[Side]) -> Result<i32, ApiError> {
    let old = invoice_read::qry(
        db,
        &format!(
            "SELECT id FROM journal_entries WHERE company_id = {company} AND document_type = {} AND document_id = {doc_id}",
            lit(doc_type)
        ),
    )
    .await?;
    for row in &old {
        invoice_read::wipe_journal(db, cell_i32_at(row, 0)).await?;
    }
    if sides.is_empty() {
        return Ok(0);
    }
    posting::write_entry(db, company, date, doc_type, doc_id, number, desc, 0, "", &posting::month_of(date), sides).await
}
