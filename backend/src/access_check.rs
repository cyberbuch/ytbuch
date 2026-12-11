//! Проверка на потребители, роли и права: членства, админ панел, лог за
//! сесиите. Тестовете вървят срещу жива Octo; при липса на база се пропускат.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Value};

use crate::db::{self, cell_i32_at, lit, Db};
use crate::{access, admin, auth, identity, login_log, members, AppState};

const ADMIN: &str = "access-test-admin";
const USER: &str = "access-test-user";
const SECRET: &str = "access-check-secret";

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

/// Чисти тестовите потребители, членствата и събитията от предишен тест.
async fn purge(db: &Db) {
    for login in [ADMIN, USER] {
        let rows = db
            .query(&format!("SELECT id FROM users WHERE email = {}", lit(login)))
            .await
            .expect("потребители");
        for row in &rows {
            let id = cell_i32_at(row, 0);
            let _ = db
                .exec(&format!("DELETE FROM user_companies WHERE user_id = {id}"))
                .await;
            let _ = db.exec(&format!("DELETE FROM user_login WHERE id = {id}")).await;
            let _ = db.exec(&format!("DELETE FROM user_session WHERE id = {id}")).await;
            let _ = db.exec(&format!("DELETE FROM users WHERE id = {id}")).await;
        }
    }
    let events = db
        .query(&format!(
            "SELECT id FROM login_events WHERE user_login = {} OR user_login = {}",
            lit(ADMIN),
            lit(USER)
        ))
        .await
        .expect("събития");
    for row in &events {
        let id = cell_i32_at(row, 0);
        let _ = db.exec(&format!("DELETE FROM login_events WHERE id = {id}")).await;
    }
}

async fn make_admin(db: &Db) -> i32 {
    let id = db.next_id("users").await.expect("id на админ");
    let hash = auth::hash_new("админ-парола-123").expect("хеш");
    db.exec(&format!(
        "INSERT INTO users (id, email, name, password_hash, role, is_active, is_super_admin, role_id, totp_enabled, created_at) \
         VALUES ({id}, {}, 'Access Admin', {}, 'user', 1, 1, 0, 0, {})",
        lit(ADMIN),
        lit(&hash),
        lit(&db::now_stamp())
    ))
    .await
    .expect("админ");
    identity::ensure_login(db, id, ADMIN).await.expect("вход");
    id
}

async fn admin_headers(st: &AppState, id: i32) -> HeaderMap {
    let ver = identity::by_id(&st.db, id)
        .await
        .expect("админ")
        .map(|u| u.ver)
        .unwrap_or(0);
    let token = auth::issue(&st.jwt_secret, ADMIN, ver).expect("jwt");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().expect("bearer"),
    );
    headers
}

async fn first_company(db: &Db) -> Option<i32> {
    let rows = db
        .query("SELECT id FROM companies ORDER BY id")
        .await
        .expect("фирми");
    rows.first().map(|r| cell_i32_at(r, 0))
}

/// Фикстура: жива база, супер администратор и роли.
async fn fixture() -> Option<(AppState, HeaderMap, i32)> {
    let db = octo().await?;
    db.migrate().await.expect("migrate");
    let st = AppState {
        db: Arc::new(db),
        jwt_secret: SECRET.into(),
    };
    purge(&st.db).await;
    members::ensure_roles(&st.db).await.expect("роли");
    let admin_id = make_admin(&st.db).await;
    let headers = admin_headers(&st, admin_id).await;
    Some((st, headers, admin_id))
}

async fn create_member(st: &AppState, headers: &HeaderMap, company: i32, role: i32) -> i32 {
    let (status, Json(created)) = access::users_create(
        State(st.clone()),
        headers.clone(),
        Json(json!({
            "email": USER,
            "name": "Access Test",
            "password": "парола-1234",
            "is_super_admin": 0,
            "memberships": [{ "company_id": company, "role_id": role }],
        })),
    )
    .await
    .expect("създаване");
    assert_eq!(status, StatusCode::CREATED);
    created["id"].as_i64().expect("id") as i32
}

#[tokio::test]
async fn memberships_are_validated_synced_and_cleaned() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some((st, headers, _)) = fixture().await else {
        return;
    };
    let Some(company) = first_company(&st.db).await else {
        return;
    };
    let accountant = members::role_id_by_name(&st.db, members::ROLE_ACCOUNTANT)
        .await
        .expect("счетоводител");
    let admin_role = members::role_id_by_name(&st.db, members::ROLE_ADMIN)
        .await
        .expect("администратор");

    // Без членство обикновен потребител не се създава — остава без достъп.
    let err = access::users_create(
        State(st.clone()),
        headers.clone(),
        Json(json!({
            "email": USER,
            "name": "Access Test",
            "password": "парола-1234",
            "is_super_admin": 0,
        })),
    )
    .await
    .err()
    .expect("422 без членство");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);

    // Несъществуваща роля също се отказва.
    let err = access::users_create(
        State(st.clone()),
        headers.clone(),
        Json(json!({
            "email": USER,
            "name": "Access Test",
            "password": "парола-1234",
            "memberships": [{ "company_id": company, "role_id": 999_999 }],
        })),
    )
    .await
    .err()
    .expect("422 с чужда роля");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);

    let id = create_member(&st, &headers, company, accountant).await;
    let user = identity::by_id(&st.db, id)
        .await
        .expect("потребител")
        .expect("има потребител");
    let perms = members::perms_for(&st.db, &user, company)
        .await
        .expect("права");
    assert!(!perms.is_empty(), "ролята дава права във фирмата");

    // Смяна на ролята през обновяване.
    let _ = access::users_update(
        State(st.clone()),
        headers.clone(),
        Path(id),
        Json(json!({
            "memberships": [{ "company_id": company, "role_id": admin_role }],
        })),
    )
    .await
    .expect("обновяване");
    assert_eq!(
        members::membership_role(&st.db, id, company)
            .await
            .expect("членство"),
        Some(admin_role)
    );

    // Изтриването маха и членствата.
    access::users_delete(State(st.clone()), headers.clone(), Path(id))
        .await
        .expect("изтриване");
    assert!(members::memberships_of(&st.db, id)
        .await
        .expect("членства")
        .is_empty());

    purge(&st.db).await;
}

#[tokio::test]
async fn admin_pack_lists_users_roles_and_companies() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some((st, headers, _)) = fixture().await else {
        return;
    };
    let Some(company) = first_company(&st.db).await else {
        return;
    };
    let accountant = members::role_id_by_name(&st.db, members::ROLE_ACCOUNTANT)
        .await
        .expect("счетоводител");
    let id = create_member(&st, &headers, company, accountant).await;

    let Json(pack) = admin::access_pack(State(st.clone()), headers.clone())
        .await
        .expect("пакет");
    let users = pack["users"].as_array().expect("потребители");
    let mine: &Value = users
        .iter()
        .find(|u| u["id"].as_i64() == Some(i64::from(id)))
        .expect("тестовият потребител");
    let memberships = mine["memberships"].as_array().expect("членства");
    assert_eq!(memberships.len(), 1, "едно членство");
    assert_eq!(
        memberships[0]["company_id"].as_i64(),
        Some(i64::from(company))
    );
    assert!(!pack["roles"].as_array().expect("роли").is_empty());
    assert!(!pack["companies"].as_array().expect("фирми").is_empty());

    purge(&st.db).await;
}

#[tokio::test]
async fn last_membership_cannot_be_removed() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some((st, headers, _)) = fixture().await else {
        return;
    };
    let Some(company) = first_company(&st.db).await else {
        return;
    };
    let accountant = members::role_id_by_name(&st.db, members::ROLE_ACCOUNTANT)
        .await
        .expect("счетоводител");
    let id = create_member(&st, &headers, company, accountant).await;

    let err = members::remove(
        State(st.clone()),
        headers.clone(),
        Path((company, id)),
    )
    .await
    .err()
    .expect("422 за последната фирма");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        members::membership_role(&st.db, id, company)
            .await
            .expect("членство"),
        Some(accountant),
        "членството остава"
    );

    purge(&st.db).await;
}

#[tokio::test]
async fn revoke_sessions_bumps_version_and_logs_event() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some((st, headers, admin_id)) = fixture().await else {
        return;
    };
    let before = identity::by_id(&st.db, admin_id)
        .await
        .expect("админ")
        .expect("има админ")
        .ver;

    let Json(res) = admin::revoke_sessions(
        State(st.clone()),
        headers.clone(),
        None,
        Path(admin_id),
    )
    .await
    .expect("прекратяване");
    assert_eq!(res["ok"], json!(true));

    let after = identity::by_id(&st.db, admin_id)
        .await
        .expect("админ")
        .expect("има админ")
        .ver;
    assert_eq!(after, before + 1, "сесията е прекратена");

    let events = login_log::index(&st.db, ADMIN, "sessions_revoked")
        .await
        .expect("лог");
    assert!(!events.is_empty(), "събитието е записано");
    assert_eq!(events[0]["event"], json!("sessions_revoked"));
    assert_eq!(events[0]["user_id"].as_i64(), Some(i64::from(admin_id)));

    // Филтърът по събитие не връща чужди събития.
    let other = login_log::index(&st.db, ADMIN, "login")
        .await
        .expect("лог");
    assert!(other.is_empty(), "няма влизания за този потребител");

    purge(&st.db).await;
}
