//! In-memory UI locale for service-side text (prompts, notices). The renderer's
//! localStorage is the only preference store.
use crate::Result;
use serde::Deserialize;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
pub enum Language {
    #[default]
    #[serde(rename = "zh-TW")]
    TraditionalChinese,
    #[serde(rename = "en")]
    English,
}
impl Language {
    pub fn choose<T>(self, zh: T, en: T) -> T {
        match self {
            Self::TraditionalChinese => zh,
            Self::English => en,
        }
    }
}
#[derive(Default)]
pub struct Locale(AtomicBool);
impl Locale {
    pub fn language(&self) -> Language {
        if self.0.load(Ordering::Acquire) {
            Language::English
        } else {
            Language::TraditionalChinese
        }
    }
    pub fn set(&self, language: Language) {
        self.0
            .store(language == Language::English, Ordering::Release);
    }
}
/// The payload of `language-set`.
pub fn parse(value: Value) -> Result<Language> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        language: Language,
    }
    serde_json::from_value::<Request>(value)
        .map(|request| request.language)
        .map_err(|_| "INVALID_REQUEST: language must be en or zh-TW".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_explicit_supported_language_requests_are_accepted() {
        assert_eq!(parse(json!({"language":"en"})).unwrap(), Language::English);
        assert_eq!(
            parse(json!({"language":"zh-TW"})).unwrap(),
            Language::TraditionalChinese
        );
        for request in [
            json!({}),
            json!({"language":"zh-CN"}),
            json!({"language":"EN"}),
            json!({"language":null}),
            json!({"language":"en","extra":true}),
            json!("en"),
        ] {
            assert!(parse(request).unwrap_err().starts_with("INVALID_REQUEST:"));
        }
        assert_eq!(Locale::default().language(), Language::TraditionalChinese);
    }
}
