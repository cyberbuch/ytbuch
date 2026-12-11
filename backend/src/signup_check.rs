//! Проверка на регистрацията с потвърждение: непотвърден акаунт не влиза,
//! токенът създава чакащата фирма, изтеклият токен се отказва.
//! Тестовете вървят срещу жива Octo; при липса на база се пропускат.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Value};

use crate::db::{self, cell_i32_at, lit, Db};
use crate::{auth, auth_flow, identity, members, session, signup, AppState};

const EMAIL: &str = "signup-test@example.com";
const EIK: &str = "SIGNUP-TEST-EIK";
const SECRET: &str = "signup-check-secret";
const PASSWORD: &str = "парола-1234";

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

/// Чисти потребителя, фирмата и токените от предишен тест.
async fn purge(db: &Db) {
    let users = db
        .query(&format!("SELECT id FROM users WHERE email = {}", lit(EMAIL)))
        .await
        .expect("потребители");
    for row in &users {
        let id = cell_i32_at(row, 0);
        for sql in [
            format!("DELETE FROM user_signup WHERE user_id = {id}"),
            format!("DELETE FROM email_confirmation_tokens WHERE user_id = {id}"),
            format!("DELETE FROM user_companies WHERE user_id = {id}"),
            format!("DELETE FROM user_login WHERE id = {id}"),
            format!("DELETE FROM user_session WHERE id = {id}"),
            format!("DELETE FROM users WHERE id = {id}"),
        ] {
            let _ = db.exec(&sql).await;
        }
    }
    let companies = db
        .query(&format!("SELECT id FROM companies WHERE eik = {}", lit(EIK)))
        .await
        .expect("фирми");
    for row in &companies {
        let id = cell_i32_at(row, 0);
        let _ = db
            .exec(&format!("DELETE FROM accounts WHERE company_id = {id}"))
            .await;
        let _ = db.exec(&format!("DELETE FROM companies WHERE id = {id}")).await;
    }
    let key = crate::companies::active_key(EMAIL);
    let settings = db
        .query(&format!(
            "SELECT id FROM settings WHERE setting_key = {}",
            lit(&key)
        ))
        .await
        .expect("настройки");
    for row in &settings {
        let id = cell_i32_at(row, 0);
        let _ = db.exec(&format!("DELETE FROM settings WHERE id = {id}")).await;
    }
}

async fn make_user(db: &Db) -> i32 {
    let id = db.next_id("users").await.expect("id на потребител");
    let hash = auth::hash_new(PASSWORD).expect("хеш");
    db.exec(&format!(
        "INSERT INTO users (id, email, name, password_hash, role, is_active, is_super_admin, role_id, totp_enabled, created_at) \
         VALUES ({id}, {}, 'Signup Test', {}, 'admin', 1, 0, 0, 0, {})",
        lit(EMAIL),
        lit(&hash),
        lit(&db::now_stamp())
    ))
    .await
    .expect("потребител");
    identity::ensure_login(db, id, EMAIL).await.expect("вход");
    id
}

async fn pending_company(db: &Db, uid: i32) {
    signup::save_pending(
        db,
        uid,
        &json!({
            "name": "Signup Test EOOD",
            "eik": EIK,
            "vat_number": "",
            "address": "",
            "city": "",
            "email": EMAIL,
        }),
    )
    .await
    .expect("чакаща фирма");
}

async fn fixture() -> Option<(AppState, i32)> {
    let db = octo().await?;
    db.migrate().await.expect("migrate");
    let st = AppState {
        db: Arc::new(db),
        jwt_secret: SECRET.into(),
    };
    purge(&st.db).await;
    members::ensure_roles(&st.db).await.expect("роли");
    let uid = make_user(&st.db).await;
    Some((st, uid))
}

fn login_body() -> Json<session::TokenBody> {
    Json(session::TokenBody {
        sub: Some(EMAIL.into()),
        email: Some(EMAIL.into()),
        password: Some(PASSWORD.into()),
    })
}

#[tokio::test]
async fn confirmation_creates_company_and_unlocks_login() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some((st, uid)) = fixture().await else {
        return;
    };

    // Акаунт без ред в user_signup е потвърден — съществуващите не се заключват.
    assert!(
        signup::is_confirmed(&st.db, uid).await.expect("потвърден"),
        "стар акаунт си остава потвърден"
    );

    pending_company(&st.db, uid).await;
    assert!(
        !signup::is_confirmed(&st.db, uid).await.expect("непотвърден"),
        "нова регистрация чака потвърждение"
    );

    // Непотвърден акаунт не влиза.
    let err = session::token(State(st.clone()), HeaderMap::new(), None, login_body())
        .await
        .err()
        .expect("403 за непотвърден");
    assert_eq!(err.0, StatusCode::FORBIDDEN);

    let token = signup::issue_token(&st.db, uid).await.expect("токен");
    assert_eq!(signup::confirm(&st.db, &token).await.expect("потвърждение"), uid);
    assert!(signup::is_confirmed(&st.db, uid).await.expect("потвърден"));

    // Фирмата е създадена, ролята е дадена и тя е активна.
    let rows = st
        .db
        .query(&format!("SELECT id FROM companies WHERE eik = {}", lit(EIK)))
        .await
        .expect("фирма");
    let cid = cell_i32_at(rows.first().expect("има фирма"), 0);
    let admin_role = members::role_id_by_name(&st.db, members::ROLE_ADMIN)
        .await
        .expect("роля");
    assert_eq!(
        members::membership_role(&st.db, uid, cid)
            .await
            .expect("членство"),
        Some(admin_role)
    );
    assert_eq!(
        crate::companies::active_company_id(&st.db, EMAIL)
            .await
            .expect("активна фирма"),
        cid
    );

    // Токенът е еднократен.
    let err = signup::confirm(&st.db, &token)
        .await
        .err()
        .expect("422 за използван токен");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);

    // След потвърждение входът работи.
    let ok = session::token(State(st.clone()), HeaderMap::new(), None, login_body())
        .await
        .expect("вход");
    assert!(ok.0["access_token"].as_str().is_some(), "издаден е токен");

    purge(&st.db).await;
}

#[tokio::test]
async fn expired_token_is_rejected() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some((st, uid)) = fixture().await else {
        return;
    };
    pending_company(&st.db, uid).await;
    let token = signup::issue_token(&st.db, uid).await.expect("токен");
    st.db
        .exec(&format!(
            "UPDATE email_confirmation_tokens SET expires_at = 1 WHERE user_id = {uid}"
        ))
        .await
        .expect("изтичане");

    let err = signup::confirm(&st.db, &token)
        .await
        .err()
        .expect("422 за изтекъл токен");
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        !signup::is_confirmed(&st.db, uid).await.expect("непотвърден"),
        "изтеклият токен не потвърждава"
    );

    purge(&st.db).await;
}

#[tokio::test]
async fn resend_answers_the_same_and_issues_token_for_unconfirmed() {
    let _lock = crate::fiscal_check::LOCK.lock().await;
    let Some((st, uid)) = fixture().await else {
        return;
    };
    pending_company(&st.db, uid).await;

    let answer = auth_flow::resend_confirmation(
        State(st.clone()),
        Json(json!({ "email": EMAIL })),
    )
    .await
    .expect("отговор");
    assert_eq!(answer.0["message"], json!(signup::RESEND_MSG));
    let tokens = st
        .db
        .query(&format!(
            "SELECT id FROM email_confirmation_tokens WHERE user_id = {uid}"
        ))
        .await
        .expect("токени");
    assert!(!tokens.is_empty(), "издаден е нов токен");

    // Непознат имейл дава същия отговор.
    let unknown = auth_flow::resend_confirmation(
        State(st.clone()),
        Json(json!({ "email": "niko-signup-test@example.com" })),
    )
    .await
    .expect("отговор");
    assert_eq!(unknown.0["message"], json!(signup::RESEND_MSG));

    purge(&st.db).await;
}
