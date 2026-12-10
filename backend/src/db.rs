//! Връзки към Octo и схемата на първата фаза.
//! Octo няма CREATE INDEX и не записва вътре в транзакция.
//! Заявките са simple query за съвместимост с използваната версия на Octo.
//! Мъртва връзка се отваря наново; запис не се повтаря, за да не се дублира.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::Mutex;
use tokio_postgres::{Client, NoTls, SimpleQueryMessage};

pub type DbResult<T> = Result<T, tokio_postgres::Error>;

/// Дали `\` е escape знаците в низовите литерали на сървъра.
static ESCAPE_BACKSLASH: AtomicBool = AtomicBool::new(false);

pub struct Db {
    url: String,
    clients: Vec<Mutex<Option<Client>>>,
    next_client: AtomicUsize,
}

impl Db {
    pub async fn connect(url: &str, pool_size: usize) -> DbResult<Self> {
        let mut clients = Vec::with_capacity(pool_size);
        clients.push(Mutex::new(Some(dial(url).await?)));
        for _ in 1..pool_size {
            clients.push(Mutex::new(Some(connect(url).await?)));
        }
        Ok(Self {
            url: url.to_string(),
            clients,
            next_client: AtomicUsize::new(0),
        })
    }

    fn slot(&self) -> &Mutex<Option<Client>> {
        let index = self.next_client.fetch_add(1, Ordering::Relaxed) % self.clients.len();
        &self.clients[index]
    }

    async fn ensure(slot: &mut Option<Client>, url: &str) -> DbResult<()> {
        let dead = match slot {
            Some(client) => client.is_closed(),
            None => true,
        };
        if dead {
            *slot = Some(connect(url).await?);
        }
        Ok(())
    }

    pub async fn migrate(&self) -> DbResult<()> {
        let mut slot = self.clients[0].lock().await;
        Self::ensure(&mut slot, &self.url).await?;
        let client = slot.as_ref().expect("ensure sets the client");
        match migrate(client).await {
            Err(e) if client.is_closed() => Err(e),
            other => other,
        }
    }

    pub async fn query(&self, sql: &str) -> DbResult<Vec<Row>> {
        let mut slot = self.slot().lock().await;
        for attempt in 0..2 {
            Self::ensure(&mut slot, &self.url).await?;
            let client = slot.as_ref().expect("ensure sets the client");
            let result = query(client, sql).await;
            let closed = client.is_closed();
            match result {
                Ok(rows) => return Ok(rows),
                Err(_) if closed && attempt == 0 => {
                    tracing::warn!("octo: reconnecting after closed connection");
                    *slot = None;
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!("two query attempts")
    }

    pub async fn exec(&self, sql: &str) -> DbResult<u64> {
        let mut slot = self.slot().lock().await;
        Self::ensure(&mut slot, &self.url).await?;
        let client = slot.as_ref().expect("ensure sets the client");
        let result = exec(client, sql).await;
        if result.is_err() && client.is_closed() {
            // Записът не се повтаря, защото може вече да е минал в базата.
            *slot = None;
        }
        result
    }

    pub async fn next_id(&self, table: &str) -> DbResult<i32> {
        let mut slot = self.slot().lock().await;
        for attempt in 0..2 {
            Self::ensure(&mut slot, &self.url).await?;
            let client = slot.as_ref().expect("ensure sets the client");
            let result = next_id(client, table).await;
            let closed = client.is_closed();
            match result {
                Ok(id) => return Ok(id),
                Err(_) if closed && attempt == 0 => {
                    tracing::warn!("octo: reconnecting after closed connection");
                    *slot = None;
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!("two next_id attempts")
    }
}

pub struct Row {
    cols: Vec<String>,
}

pub async fn connect(url: &str) -> DbResult<Client> {
    let (client, connection) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::error!("octo connection closed: {e}");
        }
    });
    Ok(client)
}

/// Връзка с повторения, докато YottaDB се вдигне. За първата връзка на пула.
async fn dial(url: &str) -> DbResult<Client> {
    let mut last = None;
    for _ in 0..20 {
        match connect(url).await {
            Ok(client) => return Ok(client),
            Err(e) => {
                tracing::warn!("octo: няма връзка, опитвам пак след 3s: {e}");
                last = Some(e);
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    }
    Err(last.expect("at least one attempt"))
}

pub async fn migrate(db: &Client) -> DbResult<()> {
    // Една миграция наведнъж: интеграционните тестове и стартът споделят база,
    // а презаписването на таблици не бива да се засича със себе си.
    static MIGRATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = MIGRATE_LOCK.lock().await;
    db.batch_execute(
        "
        CREATE TABLE IF NOT EXISTS schema_migrations (
            id INTEGER PRIMARY KEY,
            name VARCHAR
        );
        CREATE TABLE IF NOT EXISTS users (
            id INTEGER PRIMARY KEY,
            email VARCHAR,
            name VARCHAR,
            password_hash VARCHAR,
            role VARCHAR,
            is_active INTEGER,
            is_super_admin INTEGER,
            role_id INTEGER,
            totp_enabled INTEGER,
            created_at VARCHAR
        );
        CREATE TABLE IF NOT EXISTS settings (
            id INTEGER PRIMARY KEY,
            setting_key VARCHAR,
            value VARCHAR
        );
        CREATE TABLE IF NOT EXISTS companies (
            id INTEGER PRIMARY KEY,
            name VARCHAR,
            eik VARCHAR,
            vat_number VARCHAR,
            is_vat_registered INTEGER,
            vat_period VARCHAR,
            currency VARCHAR,
            address VARCHAR,
            city VARCHAR,
            post_code VARCHAR,
            phone VARCHAR,
            email VARCHAR,
            website VARCHAR,
            mol VARCHAR,
            manager_eik VARCHAR,
            accountant_name VARCHAR,
            accountant_egn VARCHAR,
            tax_authority VARCHAR,
            nap_office VARCHAR,
            iban VARCHAR,
            bic VARCHAR,
            inventory_valuation_method VARCHAR,
            fiscal_year_start_month INTEGER,
            country VARCHAR,
            manager_name VARCHAR,
            manager_egn VARCHAR,
            authorized_person_name VARCHAR,
            authorized_person_egn VARCHAR,
            vat_branch_number VARCHAR,
            tax_accounting_basis VARCHAR,
            tax_entity VARCHAR,
            software_company_name VARCHAR,
            software_id VARCHAR,
            software_version VARCHAR,
            is_part_of_group VARCHAR,
            street_name VARCHAR,
            building_number VARCHAR,
            address_building VARCHAR,
            additional_address_detail VARCHAR,
            address_type VARCHAR,
            region VARCHAR,
            settings VARCHAR,
            created_at VARCHAR
        );
        CREATE TABLE IF NOT EXISTS company_locations (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            name VARCHAR,
            location_type VARCHAR,
            street_name VARCHAR,
            building_number VARCHAR,
            city VARCHAR,
            post_code VARCHAR,
            region VARCHAR,
            country VARCHAR,
            is_main INTEGER
        );
        CREATE TABLE IF NOT EXISTS beneficial_owners (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            first_name_bg VARCHAR,
            last_name_bg VARCHAR,
            egn VARCHAR,
            first_name_latin VARCHAR,
            last_name_latin VARCHAR,
            country VARCHAR,
            ownership_percentage VARCHAR
        );
        CREATE TABLE IF NOT EXISTS ultimate_parents (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            name_bg VARCHAR,
            uic VARCHAR,
            name_latin VARCHAR,
            country VARCHAR
        );
        CREATE TABLE IF NOT EXISTS document_series (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            name VARCHAR,
            document_types VARCHAR,
            pad_width INTEGER,
            start_number INTEGER,
            next_number VARCHAR
        );
        CREATE TABLE IF NOT EXISTS accounts (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            number VARCHAR,
            name VARCHAR,
            saft_account_type VARCHAR,
            analytic_type VARCHAR,
            is_currency INTEGER
        );
        CREATE TABLE IF NOT EXISTS counterparts (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            name VARCHAR,
            counterpart_type VARCHAR,
            eik VARCHAR,
            vat_number VARCHAR,
            address VARCHAR,
            city VARCHAR,
            post_code VARCHAR,
            country VARCHAR,
            contact_person VARCHAR
        );
        CREATE TABLE IF NOT EXISTS counterpart_extra (
            id INTEGER PRIMARY KEY,
            vies_address VARCHAR,
            street_name VARCHAR,
            building_number VARCHAR,
            address_building VARCHAR,
            additional_address_detail VARCHAR,
            address_type VARCHAR,
            region VARCHAR,
            email VARCHAR,
            phone VARCHAR
        );
        CREATE TABLE IF NOT EXISTS products (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            name VARCHAR,
            code VARCHAR,
            description VARCHAR,
            unit VARCHAR,
            price VARCHAR,
            cost_price VARCHAR,
            vat_rate VARCHAR,
            is_service INTEGER,
            is_inventory INTEGER,
            inventory_account_id INTEGER,
            revenue_account_id INTEGER,
            stock_quantity VARCHAR,
            stock_value VARCHAR,
            is_active INTEGER
        );
        CREATE TABLE IF NOT EXISTS invoices (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            direction VARCHAR,
            document_type VARCHAR,
            number VARCHAR,
            issue_date VARCHAR,
            due_date VARCHAR,
            counterpart_id INTEGER,
            counterpart_name VARCHAR,
            currency VARCHAR,
            net_amount VARCHAR,
            vat_amount VARCHAR,
            total_amount VARCHAR,
            status VARCHAR,
            payment_method VARCHAR,
            notes VARCHAR
        );
        CREATE TABLE IF NOT EXISTS invoice_lines (
            id INTEGER PRIMARY KEY,
            invoice_id INTEGER,
            code VARCHAR,
            description VARCHAR,
            quantity VARCHAR,
            unit VARCHAR,
            unit_price VARCHAR,
            vat_rate VARCHAR,
            net_amount VARCHAR,
            vat_amount VARCHAR,
            total_amount VARCHAR
        );
        CREATE TABLE IF NOT EXISTS invoice_extra (
            id INTEGER PRIMARY KEY,
            tax_event_date VARCHAR,
            accounting_month VARCHAR,
            currency_rate VARCHAR,
            discount_percent VARCHAR,
            discount_amount VARCHAR,
            vat_exemption_reason VARCHAR,
            original_invoice_id INTEGER,
            location_id INTEGER,
            journal_entry_id INTEGER
        );
        CREATE TABLE IF NOT EXISTS invoice_line_extra (
            id INTEGER PRIMARY KEY,
            product_id INTEGER
        );
        CREATE TABLE IF NOT EXISTS journal_entries (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            entry_date VARCHAR,
            document_type VARCHAR,
            document_id INTEGER,
            document_number VARCHAR,
            description VARCHAR,
            vat_type VARCHAR,
            counterpart_id INTEGER,
            counterpart_name VARCHAR,
            document_date VARCHAR,
            vat_period VARCHAR
        );
        CREATE TABLE IF NOT EXISTS journal_lines (
            id INTEGER PRIMARY KEY,
            entry_id INTEGER,
            account_id INTEGER,
            account_number VARCHAR,
            account_name VARCHAR,
            direction VARCHAR,
            amount VARCHAR,
            vat_amount VARCHAR,
            currency VARCHAR,
            fx_quantity VARCHAR,
            fx_rate VARCHAR
        );
        CREATE TABLE IF NOT EXISTS user_login (
            id INTEGER PRIMARY KEY,
            username VARCHAR,
            totp_secret_b32 VARCHAR,
            totp_pending_b32 VARCHAR
        );
        CREATE TABLE IF NOT EXISTS user_recovery_codes (
            id INTEGER PRIMARY KEY,
            user_id INTEGER,
            code_hash VARCHAR,
            used INTEGER
        );
        CREATE TABLE IF NOT EXISTS password_reset_tokens (
            id INTEGER PRIMARY KEY,
            user_id INTEGER,
            token_hash VARCHAR,
            expires_at INTEGER,
            used INTEGER
        );
        CREATE TABLE IF NOT EXISTS accounting_periods (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            year INTEGER,
            month INTEGER,
            status VARCHAR,
            closed_at VARCHAR,
            notes VARCHAR
        );
        CREATE TABLE IF NOT EXISTS opening_balances (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            fiscal_year INTEGER,
            account_id INTEGER,
            debit VARCHAR,
            credit VARCHAR,
            counterpart_id INTEGER,
            product_id INTEGER,
            quantity VARCHAR,
            description VARCHAR
        );
        CREATE TABLE IF NOT EXISTS journal_files (
            id INTEGER PRIMARY KEY,
            entry_id INTEGER,
            name VARCHAR,
            mime VARCHAR,
            size INTEGER,
            path VARCHAR,
            created_at VARCHAR
        );
        CREATE TABLE IF NOT EXISTS oss_reports (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            number VARCHAR,
            report_date VARCHAR,
            vat_period VARCHAR,
            counterpart_id INTEGER,
            correction_of INTEGER,
            correction_number VARCHAR,
            correction_date VARCHAR,
            correction_period VARCHAR,
            status VARCHAR,
            journal_entry_id INTEGER,
            total_base VARCHAR,
            total_vat VARCHAR,
            total_gross VARCHAR,
            created_at VARCHAR
        );
        CREATE TABLE IF NOT EXISTS oss_report_lines (
            id INTEGER PRIMARY KEY,
            report_id INTEGER,
            line_no INTEGER,
            account_number VARCHAR,
            product_id INTEGER,
            country VARCHAR,
            supply_kind VARCHAR,
            rate_kind VARCHAR,
            rate VARCHAR,
            gross VARCHAR,
            currency VARCHAR,
            delivery_date VARCHAR,
            fx_rate VARCHAR,
            gross_eur VARCHAR,
            base_eur VARCHAR,
            vat_eur VARCHAR,
            base_fx VARCHAR,
            vat_fx VARCHAR,
            quantity VARCHAR,
            order_no VARCHAR,
            description VARCHAR
        );
        CREATE TABLE IF NOT EXISTS vat_operations (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            name VARCHAR,
            category VARCHAR,
            vat_code INTEGER,
            extra_code INTEGER,
            rate VARCHAR,
            counterpart_account_id INTEGER,
            vat_account_id INTEGER,
            protocol_117 INTEGER,
            protocol_kind VARCHAR,
            protocol_scope VARCHAR,
            oss_country VARCHAR,
            oss_rate_kind VARCHAR,
            oss_supply_kind VARCHAR,
            created_at VARCHAR
        );
        CREATE TABLE IF NOT EXISTS invoice_vat_operation (
            id INTEGER PRIMARY KEY,
            operation_id INTEGER
        );
        CREATE TABLE IF NOT EXISTS invoice_line_vat_operation (
            id INTEGER PRIMARY KEY,
            operation_id INTEGER
        );
        CREATE TABLE IF NOT EXISTS invoice_oss (
            id INTEGER PRIMARY KEY,
            country VARCHAR,
            supply_kind VARCHAR,
            rate_kind VARCHAR,
            quarter VARCHAR
        );
        CREATE TABLE IF NOT EXISTS oss_returns (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            year INTEGER,
            quarter INTEGER,
            status VARCHAR,
            data VARCHAR,
            total_payable VARCHAR,
            submitted_at VARCHAR,
            incoming_number VARCHAR,
            created_at VARCHAR,
            updated_at VARCHAR
        );
        CREATE TABLE IF NOT EXISTS oss_declarations (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            month VARCHAR,
            number VARCHAR,
            journal_entry_id INTEGER,
            total_base VARCHAR,
            created_at VARCHAR
        );
        CREATE TABLE IF NOT EXISTS margin_protocols (
            id INTEGER PRIMARY KEY,
            company_id INTEGER,
            month VARCHAR,
            kind VARCHAR,
            status VARCHAR,
            journal_entry_id INTEGER,
            total_vat VARCHAR,
            data VARCHAR,
            created_at VARCHAR
        );
        ",
    )
    .await?;
    exec(db, crate::schema5::SQL).await?;
    exec(db, crate::schema_late::SQL).await?;
    rebuild_user_session(db).await?;
    exec(db, crate::fsform::SQL).await?;
    ensure_journal_fx(db).await?;
    ensure_account_is_currency(db).await?;
    ensure_bank_format(db).await?;
    ensure_production_line_norms(db).await?;
    ensure_recipe_kind(db).await?;
    ensure_order_kind(db).await?;
    ensure_order_products(db).await?;
    ensure_order_writeoff_account(db).await?;
    ensure_invoice_margin(db).await?;
    ensure_opening_margin_price(db).await?;
    insert_missing(
        db,
        "schema_migrations",
        "id, name",
        &[(1, "1, 'phase1_auth_companies'")],
    )
    .await?;
    seed_demo(db).await?;
    mark_currency_accounts(db).await?;
    seed_audit_backfill(db).await?;
    Ok(())
}

/// Octo няма ALTER TABLE. `user_session` пази версия на сесията; ако таблицата
/// е създадена с колона `pwd_at`, презаписва се — в нея няма данни, които
/// да се пазят.
async fn rebuild_user_session(db: &Client) -> DbResult<()> {
    if query(db, "SELECT ver FROM user_session WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    exec(db, "DROP TABLE IF EXISTS user_session").await?;
    exec(
        db,
        "CREATE TABLE user_session (id INTEGER PRIMARY KEY, user_id INTEGER, ver INTEGER, \
         mfa_fails INTEGER, mfa_lock_until INTEGER)",
    )
    .await?;
    Ok(())
}

/// Octo няма ALTER TABLE: ако `journal_lines` е създадена без валутните колони,
/// таблицата се презаписва, а редовете се връщат с количество = сума и курс 1.
async fn ensure_journal_fx(db: &Client) -> DbResult<()> {
    if query(db, "SELECT currency FROM journal_lines WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    let rows = query(
        db,
        "SELECT id, entry_id, account_id, account_number, account_name, direction, amount, vat_amount \
         FROM journal_lines ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS journal_lines").await?;
    exec(
        db,
        "CREATE TABLE journal_lines (id INTEGER PRIMARY KEY, entry_id INTEGER, account_id INTEGER, \
         account_number VARCHAR, account_name VARCHAR, direction VARCHAR, amount VARCHAR, \
         vat_amount VARCHAR, currency VARCHAR, fx_quantity VARCHAR, fx_rate VARCHAR)",
    )
    .await?;
    for r in &rows {
        let amount = cell_str(r, 6);
        exec(
            db,
            &format!(
                "INSERT INTO journal_lines (id, entry_id, account_id, account_number, account_name, \
                 direction, amount, vat_amount, currency, fx_quantity, fx_rate) \
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, '', {}, '1')",
                cell_i32_at(r, 0),
                cell_i32_at(r, 1),
                cell_i32_at(r, 2),
                lit(&cell_str(r, 3)),
                lit(&cell_str(r, 4)),
                lit(&cell_str(r, 5)),
                lit(&amount),
                lit(&cell_str(r, 7)),
                lit(&amount),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Същото за `accounts.is_currency`: презаписва се със запазване на редовете;
/// групи 4xx (разчети) и 5xx (парични средства) стават валутни.
async fn ensure_account_is_currency(db: &Client) -> DbResult<()> {
    if query(db, "SELECT is_currency FROM accounts WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    let rows = query(
        db,
        "SELECT id, company_id, number, name, saft_account_type, analytic_type FROM accounts ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS accounts").await?;
    exec(
        db,
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, company_id INTEGER, number VARCHAR, \
         name VARCHAR, saft_account_type VARCHAR, analytic_type VARCHAR, is_currency INTEGER)",
    )
    .await?;
    for r in &rows {
        let number = cell_str(r, 2);
        let is_cur = i32::from(number.starts_with('4') || number.starts_with('5'));
        exec(
            db,
            &format!(
                "INSERT INTO accounts (id, company_id, number, name, saft_account_type, analytic_type, is_currency) \
                 VALUES ({}, {}, {}, {}, {}, {}, {is_cur})",
                cell_i32_at(r, 0),
                cell_i32_at(r, 1),
                lit(&number),
                lit(&cell_str(r, 3)),
                lit(&cell_str(r, 4)),
                lit(&cell_str(r, 5)),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Octo няма ALTER: ако bank_accounts е без import_format, презаписва се със
/// запазване на редовете (вид автоматизация по подразбиране „auto“).
async fn ensure_bank_format(db: &Client) -> DbResult<()> {
    if query(db, "SELECT import_format FROM bank_accounts WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    let rows = query(
        db,
        "SELECT id, company_id, iban, bic, bank_name, currency, name, account_number, gl_account_id, buffer_account_id, balance \
         FROM bank_accounts ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS bank_accounts").await?;
    exec(
        db,
        "CREATE TABLE bank_accounts (id INTEGER PRIMARY KEY, company_id INTEGER, iban VARCHAR, bic VARCHAR, \
         bank_name VARCHAR, currency VARCHAR, name VARCHAR, account_number VARCHAR, gl_account_id INTEGER, \
         buffer_account_id INTEGER, balance VARCHAR, import_format VARCHAR)",
    )
    .await?;
    for r in &rows {
        exec(
            db,
            &format!(
                "INSERT INTO bank_accounts (id, company_id, iban, bic, bank_name, currency, name, account_number, \
                 gl_account_id, buffer_account_id, balance, import_format) \
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, 'auto')",
                cell_i32_at(r, 0),
                cell_i32_at(r, 1),
                lit(&cell_str(r, 2)),
                lit(&cell_str(r, 3)),
                lit(&cell_str(r, 4)),
                lit(&cell_str(r, 5)),
                lit(&cell_str(r, 6)),
                lit(&cell_str(r, 7)),
                cell_i32_at(r, 8),
                cell_i32_at(r, 9),
                lit(&cell_str(r, 10)),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Octo няма ALTER: ако production_order_lines е без нормите и флаговете за
/// корекции, презаписва се със запазване на редовете (нормата = текущото к-во).
async fn ensure_production_line_norms(db: &Client) -> DbResult<()> {
    if query(db, "SELECT recipe_quantity FROM production_order_lines WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    let rows = query(
        db,
        "SELECT id, order_id, product_id, product_name, quantity, unit, unit_cost, amount \
         FROM production_order_lines ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS production_order_lines").await?;
    exec(
        db,
        "CREATE TABLE production_order_lines (id INTEGER PRIMARY KEY, order_id INTEGER, product_id INTEGER, \
         product_name VARCHAR, quantity VARCHAR, unit VARCHAR, unit_cost VARCHAR, amount VARCHAR, \
         recipe_quantity VARCHAR, removed INTEGER, added INTEGER)",
    )
    .await?;
    for r in &rows {
        let quantity = cell_str(r, 4);
        exec(
            db,
            &format!(
                "INSERT INTO production_order_lines (id, order_id, product_id, product_name, quantity, unit, \
                 unit_cost, amount, recipe_quantity, removed, added) \
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, 0, 0)",
                cell_i32_at(r, 0),
                cell_i32_at(r, 1),
                cell_i32_at(r, 2),
                lit(&cell_str(r, 3)),
                lit(&quantity),
                lit(&cell_str(r, 5)),
                lit(&cell_str(r, 6)),
                lit(&cell_str(r, 7)),
                lit(&quantity),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Octo няма ALTER: рецептите получават вид (production/kit_goods/kit_production);
/// заварените рецепти са „производство“.
async fn ensure_recipe_kind(db: &Client) -> DbResult<()> {
    if query(db, "SELECT kind FROM recipes WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    let rows = query(
        db,
        "SELECT id, company_id, code, name, output_product_id, output_quantity, output_unit, notes, is_active \
         FROM recipes ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS recipes").await?;
    exec(
        db,
        "CREATE TABLE recipes (id INTEGER PRIMARY KEY, company_id INTEGER, code VARCHAR, name VARCHAR, \
         output_product_id INTEGER, output_quantity VARCHAR, output_unit VARCHAR, notes VARCHAR, \
         is_active INTEGER, kind VARCHAR)",
    )
    .await?;
    for r in &rows {
        exec(
            db,
            &format!(
                "INSERT INTO recipes (id, company_id, code, name, output_product_id, output_quantity, output_unit, notes, is_active, kind) \
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, 'production')",
                cell_i32_at(r, 0),
                cell_i32_at(r, 1),
                lit(&cell_str(r, 2)),
                lit(&cell_str(r, 3)),
                cell_i32_at(r, 4),
                lit(&cell_str(r, 5)),
                lit(&cell_str(r, 6)),
                lit(&cell_str(r, 7)),
                cell_i32_at(r, 8),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Octo няма ALTER: поръчките получават вид, наследен от рецептата при създаване.
async fn ensure_order_kind(db: &Client) -> DbResult<()> {
    if query(db, "SELECT kind FROM production_orders WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    let rows = query(
        db,
        "SELECT id, company_id, number, recipe_id, output_product_id, quantity, location_id, order_date, status, notes, material_cost, journal_entry_id \
         FROM production_orders ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS production_orders").await?;
    exec(
        db,
        "CREATE TABLE production_orders (id INTEGER PRIMARY KEY, company_id INTEGER, number VARCHAR, recipe_id INTEGER, \
         output_product_id INTEGER, quantity VARCHAR, location_id INTEGER, order_date VARCHAR, status VARCHAR, \
         notes VARCHAR, material_cost VARCHAR, journal_entry_id INTEGER, kind VARCHAR)",
    )
    .await?;
    for r in &rows {
        exec(
            db,
            &format!(
                "INSERT INTO production_orders (id, company_id, number, recipe_id, output_product_id, quantity, location_id, order_date, status, notes, material_cost, journal_entry_id, kind) \
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, 'production')",
                cell_i32_at(r, 0),
                cell_i32_at(r, 1),
                lit(&cell_str(r, 2)),
                cell_i32_at(r, 3),
                cell_i32_at(r, 4),
                lit(&cell_str(r, 5)),
                cell_i32_at(r, 6),
                lit(&cell_str(r, 7)),
                lit(&cell_str(r, 8)),
                lit(&cell_str(r, 9)),
                lit(&cell_str(r, 10)),
                cell_i32_at(r, 11),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Octo няма ALTER: поръчката получава група „продукти“ (рецепта + количество),
/// а редовете — връзка към групата. Заварените поръчки стават еднопродуктови.
async fn ensure_order_products(db: &Client) -> DbResult<()> {
    if query(db, "SELECT order_product_id FROM production_order_lines WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    exec(
        db,
        "CREATE TABLE IF NOT EXISTS production_order_products (id INTEGER PRIMARY KEY, order_id INTEGER, \
         recipe_id INTEGER, product_id INTEGER, quantity VARCHAR, line_no INTEGER)",
    )
    .await?;
    let orders = query(
        db,
        "SELECT id, recipe_id, output_product_id, quantity FROM production_orders ORDER BY id",
    )
    .await?;
    let mut group_of: std::collections::HashMap<i32, i32> = std::collections::HashMap::new();
    for o in &orders {
        let oid = cell_i32_at(o, 0);
        let gid = next_id(db, "production_order_products").await?;
        exec(
            db,
            &format!(
                "INSERT INTO production_order_products (id, order_id, recipe_id, product_id, quantity, line_no) \
                 VALUES ({gid}, {oid}, {}, {}, {}, 1)",
                cell_i32_at(o, 1),
                cell_i32_at(o, 2),
                lit(&cell_str(o, 3)),
            ),
        )
        .await?;
        group_of.insert(oid, gid);
    }
    let lines = query(
        db,
        "SELECT id, order_id, product_id, product_name, quantity, unit, unit_cost, amount, recipe_quantity, removed, added \
         FROM production_order_lines ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS production_order_lines").await?;
    exec(
        db,
        "CREATE TABLE production_order_lines (id INTEGER PRIMARY KEY, order_id INTEGER, product_id INTEGER, \
         product_name VARCHAR, quantity VARCHAR, unit VARCHAR, unit_cost VARCHAR, amount VARCHAR, \
         recipe_quantity VARCHAR, removed INTEGER, added INTEGER, order_product_id INTEGER)",
    )
    .await?;
    for r in &lines {
        let oid = cell_i32_at(r, 1);
        let gid = group_of.get(&oid).copied().unwrap_or(0);
        exec(
            db,
            &format!(
                "INSERT INTO production_order_lines (id, order_id, product_id, product_name, quantity, unit, unit_cost, amount, recipe_quantity, removed, added, order_product_id) \
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {gid})",
                cell_i32_at(r, 0),
                oid,
                cell_i32_at(r, 2),
                lit(&cell_str(r, 3)),
                lit(&cell_str(r, 4)),
                lit(&cell_str(r, 5)),
                lit(&cell_str(r, 6)),
                lit(&cell_str(r, 7)),
                lit(&cell_str(r, 8)),
                cell_i32_at(r, 9),
                cell_i32_at(r, 10),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Octo няма ALTER: поръчките получават сметка за изписване на материалите
/// (по избор; 0 = от материалното правило).
async fn ensure_order_writeoff_account(db: &Client) -> DbResult<()> {
    if query(db, "SELECT writeoff_account_id FROM production_orders WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    let rows = query(
        db,
        "SELECT id, company_id, number, recipe_id, output_product_id, quantity, location_id, order_date, status, notes, material_cost, journal_entry_id, kind \
         FROM production_orders ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS production_orders").await?;
    exec(
        db,
        "CREATE TABLE production_orders (id INTEGER PRIMARY KEY, company_id INTEGER, number VARCHAR, recipe_id INTEGER, \
         output_product_id INTEGER, quantity VARCHAR, location_id INTEGER, order_date VARCHAR, status VARCHAR, \
         notes VARCHAR, material_cost VARCHAR, journal_entry_id INTEGER, kind VARCHAR, writeoff_account_id INTEGER)",
    )
    .await?;
    for r in &rows {
        exec(
            db,
            &format!(
                "INSERT INTO production_orders (id, company_id, number, recipe_id, output_product_id, quantity, location_id, order_date, status, notes, material_cost, journal_entry_id, kind, writeoff_account_id) \
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, 0)",
                cell_i32_at(r, 0),
                cell_i32_at(r, 1),
                lit(&cell_str(r, 2)),
                cell_i32_at(r, 3),
                cell_i32_at(r, 4),
                lit(&cell_str(r, 5)),
                cell_i32_at(r, 6),
                lit(&cell_str(r, 7)),
                lit(&cell_str(r, 8)),
                lit(&cell_str(r, 9)),
                lit(&cell_str(r, 10)),
                cell_i32_at(r, 11),
                lit(&cell_str(r, 12)),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Octo няма ALTER: invoice_extra получава margin_kind (марж режим).
async fn ensure_invoice_margin(db: &Client) -> DbResult<()> {
    if query(db, "SELECT margin_kind FROM invoice_extra WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    let rows = query(
        db,
        "SELECT id, tax_event_date, accounting_month, currency_rate, discount_percent, discount_amount, vat_exemption_reason, original_invoice_id, location_id, journal_entry_id \
         FROM invoice_extra ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS invoice_extra").await?;
    exec(
        db,
        "CREATE TABLE invoice_extra (id INTEGER PRIMARY KEY, tax_event_date VARCHAR, accounting_month VARCHAR, \
         currency_rate VARCHAR, discount_percent VARCHAR, discount_amount VARCHAR, vat_exemption_reason VARCHAR, \
         original_invoice_id INTEGER, location_id INTEGER, journal_entry_id INTEGER, margin_kind VARCHAR)",
    )
    .await?;
    for r in &rows {
        exec(
            db,
            &format!(
                "INSERT INTO invoice_extra (id, tax_event_date, accounting_month, currency_rate, discount_percent, discount_amount, vat_exemption_reason, original_invoice_id, location_id, journal_entry_id, margin_kind) \
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, '')",
                cell_i32_at(r, 0),
                lit(&cell_str(r, 1)),
                lit(&cell_str(r, 2)),
                lit(&cell_str(r, 3)),
                lit(&cell_str(r, 4)),
                lit(&cell_str(r, 5)),
                lit(&cell_str(r, 6)),
                cell_i32_at(r, 7),
                cell_i32_at(r, 8),
                cell_i32_at(r, 9),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Octo няма ALTER: opening_balances получава margin_price (покупна цена за марж).
async fn ensure_opening_margin_price(db: &Client) -> DbResult<()> {
    if query(db, "SELECT margin_price FROM opening_balances WHERE id = 0").await.is_ok() {
        return Ok(());
    }
    let rows = query(
        db,
        "SELECT id, company_id, fiscal_year, account_id, debit, credit, counterpart_id, product_id, quantity, description \
         FROM opening_balances ORDER BY id",
    )
    .await?;
    exec(db, "DROP TABLE IF EXISTS opening_balances").await?;
    exec(
        db,
        "CREATE TABLE opening_balances (id INTEGER PRIMARY KEY, company_id INTEGER, fiscal_year INTEGER, account_id INTEGER, \
         debit VARCHAR, credit VARCHAR, counterpart_id INTEGER, product_id INTEGER, quantity VARCHAR, description VARCHAR, margin_price VARCHAR)",
    )
    .await?;
    for r in &rows {
        exec(
            db,
            &format!(
                "INSERT INTO opening_balances (id, company_id, fiscal_year, account_id, debit, credit, counterpart_id, product_id, quantity, description, margin_price) \
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, '')",
                cell_i32_at(r, 0),
                cell_i32_at(r, 1),
                cell_i32_at(r, 2),
                cell_i32_at(r, 3),
                lit(&cell_str(r, 4)),
                lit(&cell_str(r, 5)),
                cell_i32_at(r, 6),
                cell_i32_at(r, 7),
                lit(&cell_str(r, 8)),
                lit(&cell_str(r, 9)),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Seed-натите сметки се вмъкват без is_currency (NULL) — попълва се за 4xx/5xx.
async fn mark_currency_accounts(db: &Client) -> DbResult<()> {
    let rows = query(db, "SELECT id, number, is_currency FROM accounts").await?;
    for r in &rows {
        let number = cell_str(r, 1);
        if cell_str(r, 2).is_empty() && (number.starts_with('4') || number.starts_with('5')) {
            exec(db, &format!("UPDATE accounts SET is_currency = 1 WHERE id = {}", cell_i32_at(r, 0))).await?;
        }
    }
    Ok(())
}

async fn seed_audit_backfill(db: &Client) -> DbResult<()> {
    let rows = query(db, "SELECT id FROM audit_logs").await?;
    if !rows.is_empty() {
        return Ok(());
    }
    let invs = query(
        db,
        "SELECT id, company_id, direction, number, counterpart_name, currency, total_amount, issue_date FROM invoices ORDER BY id",
    )
    .await?;
    for r in &invs {
        let id = cell_i32_at(r, 0);
        let co = cell_i32_at(r, 1);
        let dir = cell_str(r, 2);
        let num = cell_str(r, 3);
        let cp = cell_str(r, 4);
        let cur = cell_str(r, 5);
        let tot = cell_str(r, 6);
        let dt = cell_str(r, 7);
        let stamp = if dt.len() >= 10 {
            format!("{}T09:00:00Z", &dt[..10])
        } else {
            now_stamp()
        };
        let dir_bg = if dir == "in" { "входящ" } else { "изходящ" };
        let sum = format!("Създаден {dir_bg} документ № {num} — {cp}, сума {tot} {cur}");
        let aid = next_id(db, "audit_logs").await?;
        exec(
            db,
            &format!(
                "INSERT INTO audit_logs (id, company_id, user_id, user_login, user_name, entity_type, entity_id, entity_number, action, summary, old_amount, new_amount, old_data, new_data, created_at) \
                 VALUES ({aid}, {co}, 1, 'superadmin', 'Superadmin (superadmin)', 'invoice', {id}, {}, 'create', {}, '', {}, '', '', {})",
                lit(&num),
                lit(&sum),
                lit(&format!("{tot} {cur}")),
                lit(&stamp),
            ),
        )
        .await?;
    }
    let jrows = query(
        db,
        "SELECT id, company_id, entry_date, document_number, description FROM journal_entries ORDER BY id",
    )
    .await?;
    for r in &jrows {
        let id = cell_i32_at(r, 0);
        let co = cell_i32_at(r, 1);
        let dt = cell_str(r, 2);
        let num = cell_str(r, 3);
        let desc = cell_str(r, 4);
        let stamp = if dt.len() >= 10 {
            format!("{}T09:05:00Z", &dt[..10])
        } else {
            now_stamp()
        };
        let sum = format!("Създадена счетоводна статия #{id} ({num}) — {desc}");
        let aid = next_id(db, "audit_logs").await?;
        exec(
            db,
            &format!(
                "INSERT INTO audit_logs (id, company_id, user_id, user_login, user_name, entity_type, entity_id, entity_number, action, summary, old_amount, new_amount, old_data, new_data, created_at) \
                 VALUES ({aid}, {co}, 1, 'superadmin', 'Superadmin (superadmin)', 'journal', {id}, {}, 'create', {}, '', '', '', '', {})",
                lit(&num),
                lit(&sum),
                lit(&stamp),
            ),
        )
        .await?;
    }
    Ok(())
}

/// Запис само за липсващ `id`. Повторен старт довършва прекъсната стъпка.
/// Octo не записва вътре в транзакция, затова всяка миграция с данни е такава.
async fn insert_missing(db: &Client, table: &str, columns: &str, rows: &[(i32, &str)]) -> DbResult<()> {
    let mut values = Vec::new();
    for (id, vals) in rows {
        let found = query(db, &format!("SELECT id FROM {table} WHERE id = {id}")).await?;
        if found.is_empty() {
            values.push(format!("({vals})"));
        }
    }
    if values.is_empty() {
        return Ok(());
    }
    exec(
        db,
        &format!("INSERT INTO {table} ({columns}) VALUES {}", values.join(", ")),
    )
    .await?;
    Ok(())
}

async fn seed_demo(db: &Client) -> DbResult<()> {
    let n = query(db, "SELECT id FROM schema_migrations WHERE id = 2").await?;
    if !n.is_empty() {
        return Ok(());
    }
    insert_missing(
        db,
        "companies",
        "id, name, eik, is_vat_registered, currency, country, vat_period, fiscal_year_start_month, inventory_valuation_method, created_at",
        &[(1, "1, 'YT ООД', '207123456', 1, 'EUR', 'BG', 'monthly', 1, 'WAC', '2026-10-01T00:00:00Z'")],
    )
    .await?;
    exec(
        db,
        "UPDATE companies SET name = 'YT ООД', eik = '207123456', vat_number = 'BG207123456', \
         is_vat_registered = 1, vat_period = 'monthly', currency = 'EUR', country = 'BG', \
         city = 'София', post_code = '1000', address = 'бул. Витоша 1', phone = '02 000 0000', \
         email = 'office@yt.example', mol = 'Иван Петров', manager_name = 'Иван Петров', \
         street_name = 'бул. Витоша', building_number = '1', region = 'София', \
         tax_accounting_basis = 'A', nap_office = 'ТД на НАП София', \
         iban = 'BG80BNBG96611020345678', bic = 'BNBGBGSD', \
         inventory_valuation_method = 'WAC', fiscal_year_start_month = 1 \
         WHERE id = 1",
    )
    .await?;
    let key = lit("активна_фирма:superadmin");
    let setting = query(
        db,
        &format!("SELECT id FROM settings WHERE setting_key = {key}"),
    )
    .await?;
    if let Some(row) = setting.first() {
        let id = cell_i32(row);
        exec(db, &format!("UPDATE settings SET value = '1' WHERE id = {id}")).await?;
    } else {
        let id = next_id(db, "settings").await?;
        exec(
            db,
            &format!(
                "INSERT INTO settings (id, setting_key, value) VALUES ({id}, {key}, '1')"
            ),
        )
        .await?;
    }
    insert_missing(
        db,
        "company_locations",
        "id, company_id, name, location_type, street_name, building_number, city, post_code, region, country, is_main",
        &[
            (1, "1, 1, 'Офис Витоша', 'OFFICE', 'бул. Витоша', '1', 'София', '1000', 'София', 'BG', 1"),
            (2, "2, 1, 'Склад Младост', 'WAREHOUSE', 'ул. Пример', '12', 'София', '1784', 'София', 'BG', 0"),
        ],
    )
    .await?;
    insert_missing(
        db,
        "beneficial_owners",
        "id, company_id, first_name_bg, last_name_bg, egn, first_name_latin, last_name_latin, country, ownership_percentage",
        &[(1, "1, 1, 'Иван', 'Петров', '8001010000', 'Ivan', 'Petrov', 'BG', '100.00'")],
    )
    .await?;
    insert_missing(
        db,
        "ultimate_parents",
        "id, company_id, name_bg, uic, name_latin, country",
        &[(1, "1, 1, 'YT Холдинг ЕАД', '175000001', 'YT Holding', 'BG'")],
    )
    .await?;
    insert_missing(
        db,
        "document_series",
        "id, company_id, name, document_types, pad_width, start_number, next_number",
        &[(1, "1, 1, 'Фактури', '01,02,03', 10, 1, '0000000003'")],
    )
    .await?;
    insert_missing(
        db,
        "accounts",
        "id, company_id, number, name, saft_account_type, analytic_type",
        &[
            (1, "1, 1, '302', 'Материали', 'Asset', 'none'"),
            (2, "2, 1, '401', 'Доставчици', 'Liability', 'counterpart'"),
            (3, "3, 1, '411', 'Клиенти', 'Asset', 'counterpart'"),
            (4, "4, 1, '4531', 'Начислен ДДС', 'Liability', 'none'"),
            (5, "5, 1, '501', 'Каса в лева', 'Asset', 'none'"),
            (6, "6, 1, '601', 'Разходи за материали', 'Expense', 'none'"),
            (7, "7, 1, '702', 'Приходи от продажби', 'Revenue', 'none'"),
        ],
    )
    .await?;
    insert_missing(
        db,
        "counterparts",
        "id, company_id, name, counterpart_type, eik, vat_number, address, city, post_code, country, contact_person",
        &[
            (1, "1, 1, 'Клиент Демо ЕООД', 'customer', '111111111', 'BG111111111', 'ул. Клиент 2', 'Пловдив', '4000', 'BG', 'Мария Георгиева'"),
            (2, "2, 1, 'Доставчик Демо ООД', 'supplier', '222222222', 'BG222222222', 'ул. Доставчик 3', 'Варна', '9000', 'BG', 'Георги Димитров'"),
        ],
    )
    .await?;
    insert_missing(
        db,
        "products",
        "id, company_id, name, code, description, unit, price, cost_price, vat_rate, is_service, is_inventory, inventory_account_id, revenue_account_id, stock_quantity, stock_value, is_active",
        &[(1, "1, 1, 'Консултация', 'SRV-1', 'Счетоводна консултация', 'HUR', '100.00', '0.00', '20', 1, 0, 0, 7, '0', '0.00', 1")],
    )
    .await?;
    insert_missing(
        db,
        "invoices",
        "id, company_id, direction, document_type, number, issue_date, due_date, counterpart_id, counterpart_name, currency, net_amount, vat_amount, total_amount, status, payment_method, notes",
        &[
            (1, "1, 1, 'out', '01', '0000000001', '2026-10-01', '2026-10-15', 1, 'Клиент Демо ЕООД', 'EUR', '1000.00', '200.00', '1200.00', 'posted', 'bank', 'Демо продажба'"),
            (2, "2, 1, 'in', '01', '0000000042', '2026-10-02', '2026-10-16', 2, 'Доставчик Демо ООД', 'EUR', '250.00', '50.00', '300.00', 'draft', 'bank', 'Демо покупка'"),
        ],
    )
    .await?;
    insert_missing(
        db,
        "invoice_lines",
        "id, invoice_id, code, description, quantity, unit, unit_price, vat_rate, net_amount, vat_amount, total_amount",
        &[
            (1, "1, 1, 'SRV-1', 'Счетоводна консултация', '10', 'HUR', '100.00', '20', '1000.00', '200.00', '1200.00'"),
            (2, "2, 2, 'MAT-1', 'Канцеларски материали', '1', 'C62', '250.00', '20', '250.00', '50.00', '300.00'"),
        ],
    )
    .await?;
    insert_missing(
        db,
        "journal_entries",
        "id, company_id, entry_date, document_type, document_id, document_number, description, vat_type, counterpart_id, counterpart_name, document_date, vat_period",
        &[
            (1, "1, 1, '2026-10-01', '01', 1, '0000000001', 'Продажба към Клиент Демо ЕООД', 'sales', 1, 'Клиент Демо ЕООД', '2026-10-01', '2026-10'"),
            (2, "2, 1, '2026-10-02', '01', 2, '0000000042', 'Покупка от Доставчик Демо ООД', 'purchase', 2, 'Доставчик Демо ООД', '2026-10-02', '2026-10'"),
        ],
    )
    .await?;
    insert_missing(
        db,
        "journal_lines",
        "id, entry_id, account_id, account_number, account_name, direction, amount, vat_amount",
        &[
            (1, "1, 1, 3, '411', 'Клиенти', 'debit', '1200.00', '0.00'"),
            (2, "2, 1, 7, '702', 'Приходи от продажби', 'credit', '1000.00', '0.00'"),
            (3, "3, 1, 4, '4531', 'Начислен ДДС', 'credit', '200.00', '200.00'"),
            (4, "4, 2, 6, '601', 'Разходи за материали', 'debit', '250.00', '0.00'"),
            (5, "5, 2, 4, '4531', 'Начислен ДДС', 'debit', '50.00', '50.00'"),
            (6, "6, 2, 2, '401', 'Доставчици', 'credit', '300.00', '0.00'"),
        ],
    )
    .await?;
    insert_missing(
        db,
        "audit_logs",
        "id, company_id, user_id, user_login, user_name, entity_type, entity_id, entity_number, action, summary, old_amount, new_amount, old_data, new_data, created_at",
        &[
            (1, "1, 1, 1, 'superadmin', 'Superadmin (superadmin)', 'invoice', 1, '0000000001', 'create', 'Създаден изходящ документ (Фактура) № 0000000001 — Клиент Демо ЕООД, сума 1200.00 EUR', '', '1200.00 EUR', '', '', '2026-10-01T09:00:00Z'"),
            (2, "2, 1, 1, 'superadmin', 'Superadmin (superadmin)', 'journal', 1, '0000000001', 'create', 'Осчетоводен документ (Фактура) № 0000000001 — Клиент Демо ЕООД, сума 1200.00 EUR (статия #1)', '', '1200.00 EUR', '', '', '2026-10-01T09:05:00Z'"),
            (3, "3, 1, 1, 'superadmin', 'Superadmin (superadmin)', 'invoice', 2, '0000000042', 'create', 'Създаден входящ документ (Фактура) № 0000000042 — Доставчик Демо ООД, сума 300.00 EUR', '', '300.00 EUR', '', '', '2026-10-02T10:15:00Z'"),
            (4, "4, 1, 1, 'superadmin', 'Superadmin (superadmin)', 'journal', 2, '0000000042', 'create', 'Осчетоводен документ (Фактура) № 0000000042 — Доставчик Демо ООД, сума 300.00 EUR (статия #2)', '', '300.00 EUR', '', '', '2026-10-02T10:20:00Z'"),
        ],
    )
    .await?;
    insert_missing(db, "schema_migrations", "id, name", &[(2, "2, 'demo_company'")]).await?;
    Ok(())
}

pub async fn query(db: &Client, sql: &str) -> DbResult<Vec<Row>> {
    let msgs = db.simple_query(sql).await?;
    let mut rows = Vec::new();
    for msg in msgs {
        if let SimpleQueryMessage::Row(row) = msg {
            let cols = (0..row.len())
                .map(|i| row.get(i).unwrap_or("").to_string())
                .collect();
            rows.push(Row { cols });
        }
    }
    Ok(rows)
}

pub async fn exec(db: &Client, sql: &str) -> DbResult<u64> {
    let msgs = db.simple_query(sql).await?;
    let mut n = 0;
    for msg in msgs {
        if let SimpleQueryMessage::CommandComplete(c) = msg {
            n = c;
        }
    }
    Ok(n)
}

pub async fn next_id(db: &Client, table: &str) -> DbResult<i32> {
    let sql = format!("SELECT MAX(id) FROM {table}");
    let rows = query(db, &sql).await?;
    let max = rows.first().map(cell_i32).unwrap_or(0);
    Ok(max + 1)
}

/// SQL низ в единични кавички. Единичната кавичка се удвоява.
/// Ако сървърът третира `\` като escape в литералите (като Postgres с
/// `standard_conforming_strings = off`), удвояваме и обратната черта —
/// иначе вход като `\'` би затворил литерала. Режимът се засича при
/// стартиране от `detect_literal_escaping`.
pub fn lit(value: &str) -> String {
    lit_with(value, ESCAPE_BACKSLASH.load(Ordering::Relaxed))
}

fn lit_with(value: &str, escape_backslash: bool) -> String {
    let mut out = String::from("'");
    for ch in value.chars() {
        match ch {
            '\'' => out.push_str("''"),
            '\\' if escape_backslash => out.push_str("\\\\"),
            _ => out.push(ch),
        }
    }
    out.push('\'');
    out
}

/// Засича дали `\` е escape знаците в низовите литерали. `'a\\b'` е 4 знака
/// при буквално третиране и 3 при escape — пита се при стартиране, защото
/// двата режима изискват различен `lit()`.
pub async fn detect_literal_escaping(db: &Db) -> DbResult<bool> {
    let rows = db.query("SELECT length('a\\\\b')").await?;
    let escapes = rows.first().map(cell_i32) == Some(3);
    ESCAPE_BACKSLASH.store(escapes, Ordering::Relaxed);
    Ok(escapes)
}

pub fn cell_str(row: &Row, idx: usize) -> String {
    row.cols.get(idx).cloned().unwrap_or_default()
}

pub fn cell_i32(row: &Row) -> i32 {
    cell_i32_at(row, 0)
}

pub fn cell_i32_at(row: &Row, idx: usize) -> i32 {
    cell_str(row, idx).parse().unwrap_or(0)
}

pub fn now_stamp() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lit_doubles_quotes() {
        assert_eq!(lit_with("it's", false), "'it''s'");
        assert_eq!(lit_with("plain", false), "'plain'");
    }

    #[test]
    fn lit_escapes_backslash_only_in_escape_mode() {
        // Буквален режим (`standard_conforming_strings = on`): `\` е за себе си.
        assert_eq!(lit_with("a\\b", false), "'a\\b'");
        // Escape режим: `\'` не бива да затваря литерала.
        assert_eq!(lit_with("a\\b", true), "'a\\\\b'");
        assert_eq!(lit_with("\\'", true), "'\\\\'''");
    }
}
