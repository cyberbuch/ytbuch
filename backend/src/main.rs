//! ytbuch API. Първа фаза: вход, фирми, активна фирма, празно табло.

// Функциите около осчетоводяването подават много скаларни полета нарочно:
// всеки аргумент е документирано поле от дневника. Групирането им в структури
// би размътило фискалната логика без полза.
#![allow(clippy::too_many_arguments)]

mod access;
mod addr;
mod admin;
mod asset_ops;
mod assets;
mod audit;
mod auth;
mod auth_flow;
mod bank_formats;
mod bank_rules;
mod bank_tx;
mod banks;
mod closing;
mod cn8;
mod db_check;
mod companies;
mod counterparts;
mod db;
mod dec;
mod defaults;
mod dividends;
mod dump;
mod form;
mod fsform;
mod gate;
mod httpx;
mod identity;
mod invoice_lines;
mod invoice_money;
mod invoice_post;
mod idoc_print;
mod idocs;
mod invoice_print;
mod invoice_read;
mod invoice_special;
mod invoice_ubl;
mod invoices;
mod journal_manual;
mod lists;
mod login_log;
mod mfg;
mod mfg_cards;
mod mfg_files;
mod mfg_monthly;
mod mfg_print;
mod mail;
mod mat_issue;
mod master;
mod members;
mod opening;
mod pagination;
mod periods;
mod pnmap;
mod posting;
mod print_load;
mod print_sheet;
mod print_words;
mod profile;
mod rate_limit;
mod recipes;
mod related;
mod report;
mod reports;
mod reports_book;
mod reports_corr;
mod reports_data;
mod reports_fs;
mod reports_nom;
mod reports_sheet;
mod reports_trial;
mod rates;
mod s3store;
mod saft;
mod saft_export;
mod saft_gl;
mod saft_load;
mod saft_annual;
mod saft_mode;
mod saft_src;
mod saft_xml;
mod scan;
mod schema5;
mod schema_late;
mod session;
mod signup;
mod smap;
mod smap_def;
mod settings;
mod stock;
mod stock_journal;
mod stock_replay;
mod stock_report;
mod stock_rules;
mod stock_writeoff;
mod totp;
mod ubl_in;
mod ubl_xml;
mod vat;
mod vies;
mod vat_ex;
mod vat_files;
mod vat_fmt;
mod vat_line;
mod vat_margin;
mod vat_operations;
mod journal_files;
mod oss;
mod oss_rates;
mod oss_reports;
mod oss_decl;
mod oss_invoice;
mod oss_return;
mod oss_delivery;

#[cfg(test)]
mod fiscal_check;
#[cfg(test)]
mod mfg_check;
#[cfg(test)]
mod session_check;
#[cfg(test)]
mod access_check;
#[cfg(test)]
mod signup_check;

use std::env;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use crate::db::Db;

pub type ApiError = (StatusCode, Json<Value>);

pub fn api_err(status: StatusCode, detail: impl Into<String>) -> ApiError {
    (status, Json(json!({ "detail": detail.into() })))
}

#[derive(Clone)]
pub struct AppState {
    pub(crate) db: Arc<Db>,
    pub(crate) jwt_secret: String,
}

/// Първоначален superadmin само при празна база. Паролата идва от
/// `YTBUCH_SUPERADMIN_PASSWORD` или се генерира еднократно и се отпечатва
/// в лога — никога фиксирана в кода, за да не може външен да я познае.
async fn bootstrap_superadmin(db: &Db) {
    match identity::user_count(db).await {
        Ok(0) => {}
        Ok(_) => return,
        Err(e) => panic!("users: {e:?}"),
    }
    let from_env = match env::var("YTBUCH_SUPERADMIN_PASSWORD") {
        Ok(s) if !s.trim().is_empty() => Some(s),
        _ => None,
    };
    let (password, generated) = match from_env {
        Some(p) => (p, false),
        None => (hex::encode(totp::random_bytes(16).unwrap_or_else(|e| panic!("urandom: {e}"))), true),
    };
    identity::provision_superadmin(db, &password)
        .await
        .unwrap_or_else(|e| panic!("provision superadmin: {e:?}"));
    if generated {
        tracing::warn!(
            "Създаден е superadmin с еднократна парола: {password} — смени я веднага от Профил. \
             За избрана от теб парола задай YTBUCH_SUPERADMIN_PASSWORD преди първия старт."
        );
    } else {
        tracing::warn!("Създаден е superadmin от YTBUCH_SUPERADMIN_PASSWORD — смени я веднага от Профил.");
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "ytbuch=info".into()),
        )
        .init();

    let db_url = env::var("YTBUCH_DATABASE_URL").unwrap_or_else(|_| {
        "host=127.0.0.1 port=1337 user=ydb password=ydbrocks dbname=ydb sslmode=disable".into()
    });
    let db_pool_size = env::var("YTBUCH_DATABASE_POOL_SIZE")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|size| *size > 0)
        .unwrap_or(8);
    let host = env::var("YTBUCH_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = env::var("YTBUCH_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8092);

    let db = tokio::time::timeout(
        std::time::Duration::from_secs(90),
        Db::connect(&db_url, db_pool_size),
    )
    .await
    .unwrap_or_else(|_| panic!("octo: timeout"))
    .unwrap_or_else(|e| panic!("octo: {e}"));
    // Как се третира `\` в литералите — различните режими искат различен lit().
    if let Err(e) = db::detect_literal_escaping(&db).await {
        tracing::warn!("literal escaping probe: {e}");
    }
    tokio::time::timeout(std::time::Duration::from_secs(120), db.migrate())
        .await
        .unwrap_or_else(|_| panic!("migrate: timeout"))
        .unwrap_or_else(|e| panic!("migrate: {e}"));

    let db = Arc::new(db);
    // Тайна без hardcoded fallback: env или уникална за базата.
    let jwt_secret = match env::var("YTBUCH_JWT_SECRET") {
        Ok(s) if !s.trim().is_empty() => s,
        _ => settings::jwt_secret(&db)
            .await
            .unwrap_or_else(|e| panic!("jwt secret: {e:?}")),
    };
    saft::ensure_chart(&db)
        .await
        .unwrap_or_else(|e| panic!("saft chart: {e}"));
    members::ensure_roles(&db)
        .await
        .unwrap_or_else(|e| panic!("roles: {:?}", e.0));
    members::backfill(&db)
        .await
        .unwrap_or_else(|e| panic!("members backfill: {:?}", e.0));
    bootstrap_superadmin(&db).await;
    let state = AppState {
        db,
        jwt_secret,
    };
    let app = Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/readyz", get(ready))
        .route(
            "/v1/auth/token",
            post(session::token).layer(rate_limit::auth_layer()),
        )
        .route(
            "/v1/auth/mfa",
            post(session::mfa).layer(rate_limit::auth_layer()),
        )
        .route("/v1/auth/logout", post(session::logout))
        .route("/v1/auth/registration-status", get(auth_flow::registration_status))
        .route(
            "/v1/auth/confirm-email",
            post(auth_flow::confirm_email).layer(rate_limit::auth_layer()),
        )
        .route(
            "/v1/auth/resend-confirmation",
            post(auth_flow::resend_confirmation).layer(rate_limit::auth_layer()),
        )
        .route(
            "/v1/auth/register",
            post(auth_flow::register).layer(rate_limit::auth_layer()),
        )
        .route(
            "/v1/auth/forgot-password",
            post(auth_flow::forgot_password).layer(rate_limit::auth_layer()),
        )
        .route(
            "/v1/auth/reset-password",
            post(auth_flow::reset_password).layer(rate_limit::auth_layer()),
        )
        .route("/v1/me", get(session::me).patch(profile::update_name))
        .route("/v1/me/password", post(profile::change_password))
        .route("/v1/me/email", post(profile::change_email))
        .route("/v1/me/totp/start", post(profile::totp_start))
        .route("/v1/me/totp/confirm", post(profile::totp_confirm))
        .route("/v1/me/totp/disable", post(profile::totp_disable))
        .route("/v1/companies", get(companies::index).post(companies::create))
        .route(
            "/v1/companies/{id}",
            get(companies::show)
                .patch(companies::update)
                .delete(companies::delete),
        )
        .route(
            "/v1/active-company",
            get(companies::active_get).put(companies::active_set),
        )
        .route("/v1/dashboard", get(companies::dashboard))
        .route("/v1/companies/{id}/settings", get(lists::company_settings))
        .route(
            "/v1/companies/{id}/users",
            get(members::index).post(members::add),
        )
        .route(
            "/v1/companies/{id}/users/{user_id}",
            patch(members::update).delete(members::remove),
        )
        .route("/v1/accounts", get(lists::accounts).post(master::account_create))
        .route(
            "/v1/accounts/{id}",
            get(master::account_show)
                .patch(master::account_update)
                .delete(master::account_delete),
        )
        .route("/v1/accounts/seed-saft", post(saft::seed_saft))
        .route("/v1/saft/nomenclatures", get(saft::nomenclatures))
        .route("/v1/saft/export", get(saft_export::export))
        .route("/v1/units", get(saft::units))
        .route(
            "/v1/counterparts",
            get(counterparts::counterparts).post(counterparts::counterpart_create),
        )
        .route(
            "/v1/counterparts/{id}",
            get(counterparts::counterpart_show)
                .patch(counterparts::counterpart_update)
                .delete(counterparts::counterpart_delete),
        )
        .route("/v1/products", get(lists::products).post(master::product_create))
        .route("/v1/products/cn8-suggest", post(cn8::suggest))
        .route(
            "/v1/products/{id}",
            get(master::product_show)
                .patch(master::product_update)
                .delete(master::product_delete),
        )
        .route(
            "/v1/companies/{id}/locations",
            post(related::location_create),
        )
        .route(
            "/v1/company-locations/{id}",
            patch(related::location_update).delete(related::location_delete),
        )
        .route(
            "/v1/companies/{id}/beneficial-owners",
            post(related::owner_create),
        )
        .route(
            "/v1/beneficial-owners/{id}",
            patch(related::owner_update).delete(related::owner_delete),
        )
        .route(
            "/v1/companies/{id}/ultimate-parents",
            post(related::parent_create),
        )
        .route(
            "/v1/ultimate-parents/{id}",
            patch(related::parent_update).delete(related::parent_delete),
        )
        .route(
            "/v1/companies/{id}/document-series",
            post(related::series_create),
        )
        .route(
            "/v1/document-series/{id}",
            patch(related::series_update).delete(related::series_delete),
        )
        .route(
            "/v1/system-settings",
            get(settings::index).put(settings::update),
        )
        .route("/v1/system-settings/smtp-test", post(mail::smtp_test))
        .route("/v1/system-settings/db-check", get(db_check::integrity))
        .route("/v1/system-settings/s3-test", post(s3store::s3_test))
        .route("/v1/system-settings/s3-backup", post(s3store::s3_backup))
        .route("/v1/system-settings/s3-backups", get(s3store::s3_list))
        .route("/v1/system-settings/s3-delete", post(s3store::s3_delete))
        .route("/v1/invoices", get(invoice_read::invoices).post(invoices::create))
        .route("/v1/invoices/next-number", get(invoices::next_number))
        .route("/v1/invoices/bulk/post", post(invoice_post::bulk_post))
        .route("/v1/invoices/bulk/unpost", post(invoice_post::bulk_unpost))
        .route("/v1/invoices/bulk/delete", post(invoices::bulk_delete))
        .route(
            "/v1/invoices/{id}",
            get(invoice_read::invoice_show)
                .patch(invoices::update)
                .delete(invoices::delete),
        )
        .route("/v1/invoices/{id}/post", post(invoice_post::post))
        .route("/v1/invoices/{id}/issue-protocol", post(invoice_special::issue_protocol))
        .route("/v1/invoices/{id}/issue-customs", post(invoice_special::issue_customs))
        .route("/v1/invoices/{id}/print", get(invoice_print::print))
        .route("/v1/invoices/{id}/ubl", get(invoice_ubl::export))
        .route("/v1/journal", get(lists::journal).post(journal_manual::create))
        .route("/v1/journal/bulk/delete", post(journal_manual::bulk_delete))
        .route(
            "/v1/journal/{id}",
            get(lists::journal_show)
                .put(journal_manual::update)
                .patch(journal_manual::update)
                .delete(journal_manual::delete),
        )
        .route("/v1/accounting-periods", get(periods::index))
        .route("/v1/accounting-periods/close", post(periods::close))
        .route("/v1/accounting-periods/reopen", post(periods::reopen))
        .route("/v1/closing-operations/preview", get(closing::preview))
        .route("/v1/closing-operations/run", post(closing::run))
        .route("/v1/closing-steps", get(closing::steps))
        .route("/v1/vat/margin", get(vat_margin::show).post(vat_margin::create).delete(vat_margin::delete))
        .route("/v1/vat/margin/print", get(vat_margin::print))
        .route("/v1/vat-operations", get(vat_operations::index).post(vat_operations::create))
        .route("/v1/vat-operations/mass-accounts", post(vat_operations::mass_accounts))
        .route("/v1/vat-operations/copy-from", post(vat_operations::copy_from))
        .route("/v1/vat-operations/{id}", axum::routing::patch(vat_operations::update).delete(vat_operations::remove))
        .route("/v1/vat-operations/{id}/copy", post(vat_operations::copy))
        .route("/v1/oss/status", get(oss::status))
        .route("/v1/oss/countries", get(oss_reports::countries))
        .route("/v1/oss/quarters", get(oss::quarters))
        .route("/v1/oss/declarations", get(oss_decl::index).post(oss_decl::create).delete(oss_decl::remove))
        .route("/v1/oss/deliveries", get(oss_delivery::index))
        .route("/v1/oss/returns", get(oss_return::index).post(oss_return::prepare).delete(oss_return::remove))
        .route("/v1/oss/returns/list", get(oss_return::list))
        .route("/v1/oss/returns/submit", post(oss_return::submit))
        .route("/v1/oss/returns/unsubmit", post(oss_return::unsubmit))
        .route("/v1/oss/returns/print", get(oss_return::print))
        .route("/v1/oss/reports", get(oss_reports::index).post(oss_reports::create))
        .route("/v1/oss/reports/{id}", get(oss_reports::show).patch(oss_reports::update).delete(oss_reports::remove))
        .route("/v1/oss/reports/{id}/preview", get(oss_reports::preview))
        .route("/v1/oss/reports/{id}/create", post(oss_reports::confirm))
        .route("/v1/oss/reports/{id}/copy", post(oss_reports::copy))
        .route("/v1/oss/reports/{id}/print", get(oss_reports::print))
        .route("/v1/journal/{id}/files", get(journal_files::list).post(journal_files::upload))
        .route("/v1/journal/{id}/files/{fid}", get(journal_files::download).delete(journal_files::delete))
        .route(
            "/v1/opening-balances",
            get(opening::index).post(opening::create),
        )
        .route(
            "/v1/opening-balances/{id}",
            patch(opening::update).delete(opening::delete),
        )
        .route("/v1/vat/registers", get(vat::registers))
        .route("/v1/vat/return", get(vat::registers))
        .route("/v1/vat/export", get(vat::export))
        .route("/v1/vat/manual", axum::routing::put(vat::manual_save))
        .route("/v1/vat-exemptions", get(vat_ex::index))
        .route("/v1/bank-accounts", get(banks::index).post(banks::create))
        .route(
            "/v1/bank-accounts/{id}",
            patch(banks::update).delete(banks::delete),
        )
        .route("/v1/bank-transactions", get(bank_tx::index))
        .route("/v1/bank-transactions/preview", post(bank_tx::preview))
        .route("/v1/bank-transactions/import", post(bank_tx::import))
        .route("/v1/bank-transactions/bulk/delete", post(bank_tx::bulk_delete))
        .route("/v1/bank-transactions/{id}/book", post(bank_tx::book))
        .route("/v1/bank-transactions/{id}/reallocate", post(bank_tx::reallocate))
        .route("/v1/bank-transactions/{id}", delete(bank_tx::delete))
        .route("/v1/bank-matching-rules", get(bank_rules::index).post(bank_rules::create))
        .route(
            "/v1/bank-matching-rules/{id}",
            patch(bank_rules::update).delete(bank_rules::delete),
        )
        .route("/v1/bank-matching-rules/defaults", post(bank_rules::defaults))
        .route(
            "/v1/bank-transactions/auto-allocate",
            post(bank_rules::auto_allocate),
        )
        .route(
            "/v1/bank-transactions/auto-allocate/preview",
            post(bank_rules::preview),
        )
        .route(
            "/v1/fixed-asset-categories",
            get(assets::categories).post(assets::category_create),
        )
        .route(
            "/v1/fixed-asset-categories/{id}",
            patch(assets::category_update).delete(assets::category_delete),
        )
        .route("/v1/fixed-assets", get(assets::index).post(assets::create))
        .route("/v1/fixed-assets/depreciation/preview", post(asset_ops::preview))
        .route("/v1/fixed-assets/depreciation/post", post(asset_ops::post_dep))
        .route(
            "/v1/fixed-assets/{id}",
            patch(assets::update).delete(assets::delete),
        )
        .route("/v1/fixed-assets/{id}/revalue", post(asset_ops::revalue))
        .route("/v1/fixed-assets/{id}/move", post(asset_ops::move_asset))
        .route("/v1/fixed-assets/{id}/conserve", post(asset_ops::conserve))
        .route("/v1/fixed-assets/{id}/end-conserve", post(asset_ops::end_conserve))
        .route("/v1/fixed-assets/{id}/dispose", post(asset_ops::dispose))
        .route("/v1/fixed-assets/{id}/events", get(asset_ops::events))
        .route("/v1/inventory/at-location", get(stock::at_location))
        .route("/v1/stock/rules", get(stock_rules::index).post(stock_rules::create))
        .route("/v1/stock/rules/{id}", delete(stock_rules::delete))
        .route("/v1/stock/rebuild", post(stock_writeoff::rebuild))
        .route("/v1/stock/writeoff", post(stock_writeoff::post))
        .route("/v1/stock/report", get(stock_report::report))
        .route("/v1/material-issues", get(mat_issue::index).post(mat_issue::create))
        .route(
            "/v1/material-issues/{id}",
            get(mat_issue::show).patch(mat_issue::update).delete(mat_issue::delete),
        )
        .route("/v1/material-issues/{id}/confirm", post(mat_issue::confirm))
        .route("/v1/material-issues/{id}/unpost", post(mat_issue::unpost))
        .route("/v1/internal-docs/next-number", get(idocs::next_number))
        .route("/v1/internal-docs", get(idocs::index).post(idocs::create))
        .route(
            "/v1/internal-docs/{id}",
            get(idocs::show).patch(idocs::update).delete(idocs::delete),
        )
        .route("/v1/internal-docs/{id}/confirm", post(idocs::confirm))
        .route("/v1/internal-docs/{id}/print", get(idoc_print::print))
        .route("/v1/recipes", get(recipes::index).post(recipes::create))
        .route(
            "/v1/recipes/{id}",
            get(recipes::show).patch(recipes::update).delete(recipes::delete),
        )
        .route("/v1/recipes/{id}/copy", post(recipes::copy))
        .route("/v1/production-orders", get(mfg::index).post(mfg::create))
        .route(
            "/v1/production-orders/{id}",
            get(mfg::show).patch(mfg::update).delete(mfg::delete),
        )
        .route("/v1/production-orders/{id}/preview", get(mfg::preview))
        .route("/v1/production-orders/{id}/confirm", post(mfg::confirm))
        .route("/v1/production-orders/{id}/copy", post(mfg::copy))
        .route("/v1/production-orders/{id}/unpost", post(mfg::unpost))
        .route("/v1/production-orders/{id}/print", get(mfg_print::print))
        .route(
            "/v1/production-orders/{id}/files",
            get(mfg_files::list)
                .post(mfg_files::upload)
                .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route(
            "/v1/production-orders/{id}/files/{fid}",
            get(mfg_files::download).delete(mfg_files::delete),
        )
        .route("/v1/mfg-cards", get(mfg_cards::index).post(mfg_cards::create))
        .route(
            "/v1/mfg-cards/{id}",
            get(mfg_cards::show).patch(mfg_cards::update).delete(mfg_cards::delete),
        )
        .route("/v1/mfg-overhead", get(mfg_cards::overhead_show).put(mfg_cards::overhead_put))
        .route("/v1/mfg-monthly", get(mfg_monthly::index).post(mfg_monthly::draft))
        .route("/v1/mfg-monthly/skip", post(mfg_monthly::skip))
        .route(
            "/v1/mfg-monthly/{id}",
            get(mfg_monthly::show).patch(mfg_monthly::update).delete(mfg_monthly::delete),
        )
        .route("/v1/mfg-monthly/{id}/preview", get(mfg_monthly::preview))
        .route("/v1/mfg-monthly/{id}/run", post(mfg_monthly::run))
        .route("/v1/mfg-monthly/{id}/unpost", post(mfg_monthly::unpost))
        .route(
            "/v1/dividend-distributions",
            get(dividends::index).post(dividends::create),
        )
        .route(
            "/v1/dividend-distributions/{id}",
            get(dividends::show).patch(dividends::update).delete(dividends::delete),
        )
        .route("/v1/dividends/{id}/pay", post(dividends::pay))
        .route("/v1/reports", get(reports::index))
        .route("/v1/reports/export", get(reports::export))
        .route("/v1/audit-logs", get(audit::index))
        .route(
            "/v1/audit-logs/{entity_type}/{entity_id}",
            get(audit::entity_history),
        )
        .route("/v1/fs/lines", get(fsform::lines))
        .route("/v1/fs/formulas", get(fsform::index).put(fsform::put))
        .route("/v1/fs/formulas/defaults", post(fsform::defaults))
        .route("/v1/fs/formulas/validate", post(fsform::validate))
        .route("/v1/fs/formulas/clear", post(fsform::clear))
        .route("/v1/users", get(access::users_index).post(access::users_create))
        .route(
            "/v1/users/{id}",
            patch(access::users_update).delete(access::users_delete),
        )
        .route("/v1/roles", get(access::roles_index).post(access::roles_create))
        .route(
            "/v1/roles/{id}",
            patch(access::roles_update).delete(access::roles_delete),
        )
        .route("/v1/admin/access", get(admin::access_pack))
        .route("/v1/admin/login-events", get(admin::login_events))
        .route(
            "/v1/admin/users/{id}/revoke-sessions",
            post(admin::revoke_sessions),
        )
        .route("/v1/exchange-rates", get(rates::index))
        .route("/v1/exchange-rates/rate", get(rates::rate))
        .route("/v1/exchange-rates/cross", get(rates::cross))
        .route("/v1/exchange-rates/import", post(rates::import))
        .route("/v1/counterparts/vies-lookup", get(vies::lookup))
        .route("/v1/counterparts/vies", post(vies::create))
        .route("/v1/addresses/parse", post(addr::parse))
        .route("/v1/saft/movement-mappings", get(smap::index).post(smap::create))
        .route("/v1/saft/movement-mappings/defaults", post(smap::defaults))
        .route(
            "/v1/saft/movement-mappings/{id}",
            patch(smap::update).delete(smap::delete),
        )
        .route("/v1/scans/extract", post(scan::extract))
        .route("/v1/scans/ubl", post(ubl_in::import))
        .route("/v1/product-name-mappings", get(pnmap::index).post(pnmap::save))
        .fallback(fallback)
        .layer(rate_limit::general_layer(&state.jwt_secret))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            gate::gate,
        ))
        .with_state(state);

    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("bind {addr}: {e}"));
    tracing::info!("ytbuch API on http://{addr}");
    // tower_governor чете peer IP от ConnectInfo. axum 0.8 го слага само
    // ако сървисът е с into_make_service_with_connect_info.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .unwrap_or_else(|e| panic!("serve: {e}"));
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn fallback(method: Method, uri: axum::http::Uri) -> Response {
    if method == Method::GET && uri.path().starts_with("/v1/") {
        return Json(json!({ "items": [], "count": 0, "limit": 50, "offset": 0 })).into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": "Not Found" })),
    )
        .into_response()
}

async fn ready(State(st): State<AppState>) -> Result<Json<Value>, ApiError> {
    st.db.query( "SELECT 1")
        .await
        .map_err(|e| api_err(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
    Ok(Json(json!({ "status": "ok", "database": "up" })))
}


