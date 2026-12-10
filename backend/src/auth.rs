//! Вход като bagabuch: SHA-256 на `bagabuch|{email}|{password}`, JWT HS256.
//! Нови пароли се хешират с argon2id; старите SHA-256 хешове се сменят
//! при следващ успешен вход.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::http::HeaderMap;
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::api_err;
use crate::ApiError;

const TTL_SEC: usize = 604800;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,
    pub iat: usize,
    pub exp: usize,
    pub iss: String,
    #[serde(default)]
    pub mfa: i64,
    /// Версия на сесията. Расте при всяка смяна на паролата — старите токени
    /// отпадат. Токените от преди въвеждането имат 0 и остават валидни.
    #[serde(default)]
    pub ver: i64,
}

pub fn hash_password(email: &str, password: &str) -> String {
    let raw = format!("bagabuch|{email}|{password}");
    let dig = Sha256::digest(raw.as_bytes());
    hex::encode(dig)
}

/// Нов паролен хеш: argon2id като PHC низ (`$argon2id$...`).
pub fn hash_new(password: &str) -> Result<String, ApiError> {
    let mut raw = [0u8; 16];
    getrandom::getrandom(&mut raw).map_err(|e| api_err(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let salt = SaltString::encode_b64(&raw).map_err(|e| api_err(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| api_err(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// Резултат от проверка на парола. `Rehash` значи стари sha256 хеш:
/// паролата е вярна, но трябва да се запише отново с argon2.
pub enum PasswordCheck {
    Ok,
    Rehash,
    Fail,
}

pub fn check_password(stored: &str, email: &str, password: &str) -> PasswordCheck {
    if stored.starts_with("$argon2") {
        let Ok(parsed) = PasswordHash::new(stored) else {
            return PasswordCheck::Fail;
        };
        return match Argon2::default().verify_password(password.as_bytes(), &parsed) {
            Ok(()) => PasswordCheck::Ok,
            Err(_) => PasswordCheck::Fail,
        };
    }
    if stored == hash_password(email, password) {
        PasswordCheck::Rehash
    } else {
        PasswordCheck::Fail
    }
}

/// Фиктивна проверка при липсващ потребител — входът да отнема същото
/// време и да не издава кои имейли съществуват.
pub fn burn_password_check(password: &str) {
    use std::sync::OnceLock;
    static DUMMY: OnceLock<String> = OnceLock::new();
    let hash = DUMMY.get_or_init(|| hash_new("burn-only").expect("argon2"));
    let _ = check_password(hash, "burn", password);
}

fn encode_claims(secret: &str, claims: &Claims) -> Result<String, ApiError> {
    encode(
        &Header::default(),
        claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|e| api_err(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// Издава токен за сесия. `ver` е версията на сесията на потребителя —
/// тя расте при смяна на паролата и старите токени отпадат.
pub fn issue(secret: &str, sub: &str, ver: i64) -> Result<String, ApiError> {
    let now = chrono::Utc::now().timestamp() as usize;
    encode_claims(
        secret,
        &Claims {
            sub: sub.to_string(),
            iat: now,
            exp: now + TTL_SEC,
            iss: "ytbuch".into(),
            mfa: 0,
            ver,
        },
    )
}

pub fn issue_mfa(secret: &str, sub: &str, ver: i64) -> Result<String, ApiError> {
    let now = chrono::Utc::now().timestamp() as usize;
    encode_claims(
        secret,
        &Claims {
            sub: sub.to_string(),
            iat: now,
            exp: now + 300,
            iss: "ytbuch".into(),
            mfa: 1,
            ver,
        },
    )
}

fn decode_claims(secret: &str, token: &str) -> Result<Claims, ApiError> {
    let mut validation = Validation::new(jsonwebtoken::Algorithm::HS256);
    validation.set_issuer(&["ytbuch"]);
    // Изрично изискваме exp: невалиден тип на claim да не минава като липсващ
    // (type confusion, RUSTSEC за jsonwebtoken < 10.3).
    validation.validate_exp = true;
    validation.validate_nbf = false;
    validation.required_spec_claims = ["exp".to_string()].into_iter().collect();
    let data = decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .map_err(|_| api_err(axum::http::StatusCode::UNAUTHORIZED, "невалиден токен"))?;
    Ok(data.claims)
}

/// Токенът от заявката, проверен по подпис. Връща и mfa токените —
/// те важат само за `/v1/auth/mfa` и се отхвърлят от `subject`.
pub fn claims(secret: &str, headers: &HeaderMap) -> Result<Claims, ApiError> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .unwrap_or("");
    if token.is_empty() {
        return Err(api_err(axum::http::StatusCode::UNAUTHORIZED, "липсва токен"));
    }
    decode_claims(secret, token)
}

/// Потребителят от токен, ако подписът е верен. Без връзка с базата —
/// за лимита на заявките, който трябва да разпознава истински токен.
pub fn verify_subject(secret: &str, token: &str) -> Option<String> {
    decode_claims(secret, token).ok().map(|c| c.sub)
}

pub fn ttl() -> usize {
    TTL_SEC
}

pub fn subject(secret: &str, headers: &HeaderMap) -> Result<String, ApiError> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .unwrap_or("");
    if token.is_empty() {
        return Err(api_err(axum::http::StatusCode::UNAUTHORIZED, "липсва токен"));
    }
    let claims = decode_claims(secret, token)?;
    if claims.mfa == 1 {
        return Err(api_err(axum::http::StatusCode::UNAUTHORIZED, "невалиден токен"));
    }
    Ok(claims.sub)
}

pub fn mfa_subject(secret: &str, token: &str) -> Result<String, ApiError> {
    let claims = decode_claims(secret, token).map_err(|_| {
        api_err(
            axum::http::StatusCode::UNAUTHORIZED,
            "изтекъл или невалиден 2FA токен",
        )
    })?;
    if claims.mfa != 1 || claims.sub.is_empty() {
        return Err(api_err(
            axum::http::StatusCode::UNAUTHORIZED,
            "изтекъл или невалиден 2FA токен",
        ));
    }
    Ok(claims.sub)
}

#[cfg(test)]
mod tests {
    use super::{check_password, hash_new, hash_password, PasswordCheck};

    #[test]
    fn new_hash_verifies() {
        let hash = hash_new("парола-123").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(matches!(
            check_password(&hash, "a@b.c", "парола-123"),
            PasswordCheck::Ok
        ));
        assert!(matches!(
            check_password(&hash, "a@b.c", "грешна"),
            PasswordCheck::Fail
        ));
    }

    #[test]
    fn legacy_hash_wants_rehash() {
        let legacy = hash_password("a@b.c", "стара-парола");
        assert!(matches!(
            check_password(&legacy, "a@b.c", "стара-парола"),
            PasswordCheck::Rehash
        ));
        assert!(matches!(
            check_password(&legacy, "a@b.c", "друга"),
            PasswordCheck::Fail
        ));
    }
}

#[cfg(test)]
mod jwt_tests {
    use super::*;

    /// Type confusion (jsonwebtoken < 10.3): exp като низ или липсващ exp
    /// не трябва да минава като валиден токен.
    #[test]
    fn malformed_or_missing_exp_is_rejected() {
        let secret = "test-secret-key";
        let key = EncodingKey::from_secret(secret.as_bytes());
        let string_exp = serde_json::json!({"sub": "x", "iat": 1, "exp": "99999999999", "iss": "ytbuch"});
        let token = encode(&Header::default(), &string_exp, &key).expect("encode");
        assert!(decode_claims(secret, &token).is_err(), "exp като низ трябва да се отказва");
        let no_exp = serde_json::json!({"sub": "x", "iat": 1, "iss": "ytbuch"});
        let token2 = encode(&Header::default(), &no_exp, &key).expect("encode");
        assert!(decode_claims(secret, &token2).is_err(), "липсващ exp трябва да се отказва");
        let ok = issue(secret, "x", 0).expect("issue");
        assert!(decode_claims(secret, &ok).is_ok(), "валидният токен минава");
    }
}
