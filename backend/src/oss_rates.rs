//! Държави от ЕС за OSS режима: предложение за ставка и валута.
//! Стойностите са ориентировъчни — счетоводителят може да ги смени.

use serde_json::{json, Value};

pub(crate) struct Country {
    pub code: &'static str,
    pub name: &'static str,
    pub currency: &'static str,
    pub standard: &'static str,
    pub reduced: &'static str,
    /// Северна Ирландия: само стоки (протокол „XI“).
    pub goods_only: bool,
}

pub(crate) const COUNTRIES: &[Country] = &[
    Country { code: "AT", name: "Австрия", currency: "EUR", standard: "20", reduced: "10", goods_only: false },
    Country { code: "BE", name: "Белгия", currency: "EUR", standard: "21", reduced: "6", goods_only: false },
    Country { code: "BG", name: "България", currency: "EUR", standard: "20", reduced: "9", goods_only: false },
    Country { code: "HR", name: "Хърватия", currency: "EUR", standard: "25", reduced: "5", goods_only: false },
    Country { code: "CY", name: "Кипър", currency: "EUR", standard: "19", reduced: "5", goods_only: false },
    Country { code: "CZ", name: "Чехия", currency: "CZK", standard: "21", reduced: "12", goods_only: false },
    Country { code: "DK", name: "Дания", currency: "DKK", standard: "25", reduced: "", goods_only: false },
    Country { code: "EE", name: "Естония", currency: "EUR", standard: "24", reduced: "9", goods_only: false },
    Country { code: "FI", name: "Финландия", currency: "EUR", standard: "25.5", reduced: "10", goods_only: false },
    Country { code: "FR", name: "Франция", currency: "EUR", standard: "20", reduced: "5.5", goods_only: false },
    Country { code: "DE", name: "Германия", currency: "EUR", standard: "19", reduced: "7", goods_only: false },
    Country { code: "GR", name: "Гърция", currency: "EUR", standard: "24", reduced: "6", goods_only: false },
    Country { code: "HU", name: "Унгария", currency: "HUF", standard: "27", reduced: "5", goods_only: false },
    Country { code: "IE", name: "Ирландия", currency: "EUR", standard: "23", reduced: "9", goods_only: false },
    Country { code: "IT", name: "Италия", currency: "EUR", standard: "22", reduced: "4", goods_only: false },
    Country { code: "LV", name: "Латвия", currency: "EUR", standard: "21", reduced: "5", goods_only: false },
    Country { code: "LT", name: "Литва", currency: "EUR", standard: "21", reduced: "5", goods_only: false },
    Country { code: "LU", name: "Люксембург", currency: "EUR", standard: "17", reduced: "8", goods_only: false },
    Country { code: "MT", name: "Малта", currency: "EUR", standard: "18", reduced: "5", goods_only: false },
    Country { code: "NL", name: "Нидерландия", currency: "EUR", standard: "21", reduced: "9", goods_only: false },
    Country { code: "PL", name: "Полша", currency: "PLN", standard: "23", reduced: "5", goods_only: false },
    Country { code: "PT", name: "Португалия", currency: "EUR", standard: "23", reduced: "6", goods_only: false },
    Country { code: "RO", name: "Румъния", currency: "RON", standard: "21", reduced: "5", goods_only: false },
    Country { code: "SK", name: "Словакия", currency: "EUR", standard: "23", reduced: "5", goods_only: false },
    Country { code: "SI", name: "Словения", currency: "EUR", standard: "22", reduced: "5", goods_only: false },
    Country { code: "ES", name: "Испания", currency: "EUR", standard: "21", reduced: "4", goods_only: false },
    Country { code: "SE", name: "Швеция", currency: "SEK", standard: "25", reduced: "6", goods_only: false },
    Country { code: "XI", name: "Северна Ирландия", currency: "GBP", standard: "20", reduced: "5", goods_only: true },
];

pub(crate) fn find(code: &str) -> Option<&'static Country> {
    let c = code.trim().to_ascii_uppercase();
    COUNTRIES.iter().find(|x| x.code == c)
}

pub(crate) fn suggest_rate(code: &str, rate_kind: &str) -> &'static str {
    match find(code) {
        Some(c) if rate_kind == "reduced" && !c.reduced.is_empty() => c.reduced,
        Some(c) => c.standard,
        None => "",
    }
}

pub(crate) fn list_json() -> Value {
    json!({ "items": COUNTRIES.iter().map(|c| json!({
        "code": c.code,
        "name": c.name,
        "currency": c.currency,
        "standard": c.standard,
        "reduced": c.reduced,
        "goods_only": c.goods_only,
    })).collect::<Vec<_>>() })
}