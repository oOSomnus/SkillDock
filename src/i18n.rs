use std::{borrow::Cow, env, fmt};

use anyhow::{Error, Result};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Language {
    #[default]
    English,
    Chinese,
}

impl Language {
    pub fn system() -> Self {
        Self::system_locale(|key| env::var(key).ok())
    }

    fn system_locale(mut get: impl FnMut(&str) -> Option<String>) -> Self {
        ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"]
            .into_iter()
            .filter_map(&mut get)
            .find_map(|value| Self::supported_locale(&value))
            .unwrap_or_default()
    }

    pub fn from_locale(locale: &str) -> Self {
        Self::supported_locale(locale).unwrap_or_default()
    }

    fn supported_locale(locale: &str) -> Option<Self> {
        locale.split(':').find_map(|entry| {
            match entry.trim().split(['-', '_', '.', '@']).next()? {
                code if code.eq_ignore_ascii_case("zh") => Some(Self::Chinese),
                code if ["en", "C", "POSIX"]
                    .iter()
                    .any(|tag| code.eq_ignore_ascii_case(tag)) =>
                {
                    Some(Self::English)
                }
                _ => None,
            }
        })
    }

    pub fn text<'a>(self, english: &'a str, chinese: &'a str) -> &'a str {
        match self {
            Self::English => english,
            Self::Chinese => chinese,
        }
    }

    pub fn count(self, count: usize, singular: &str, plural: &str, chinese: &str) -> String {
        let unit = self.text(if count == 1 { singular } else { plural }, chinese);
        format!("{count} {unit}")
    }

    pub(crate) fn key(self) -> &'static str {
        self.text("en", "zh-CN")
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct LocalizedText {
    english: Cow<'static, str>,
    chinese: Cow<'static, str>,
}

impl LocalizedText {
    pub fn new(
        english: impl Into<Cow<'static, str>>,
        chinese: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            english: english.into(),
            chinese: chinese.into(),
        }
    }

    pub fn plain(text: String) -> Self {
        Self::new(text.clone(), text)
    }

    pub fn get(&self, language: Language) -> &str {
        language.text(&self.english, &self.chinese)
    }

    pub fn prefixed(self, prefix: Self) -> Self {
        Self::new(
            format!("{}: {}", prefix.english, self.english),
            format!("{}：{}", prefix.chinese, self.chinese),
        )
    }

    pub fn from_error(error: &Error) -> Self {
        let mut english = Vec::new();
        let mut chinese = Vec::new();
        for cause in error.chain() {
            let message = cause.downcast_ref::<Self>().or_else(|| {
                cause
                    .downcast_ref::<ErrorContext>()
                    .map(|context| &context.message)
            });
            if let Some(message) = message {
                english.push(message.get(Language::English).to_owned());
                chinese.push(message.get(Language::Chinese).to_owned());
            } else {
                let detail = cause.to_string();
                english.push(detail.clone());
                chinese.push(detail);
            }
        }
        Self::new(english.join(": "), chinese.join("："))
    }
}

impl fmt::Display for LocalizedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.english)
    }
}

impl std::error::Error for LocalizedText {}

#[derive(Debug)]
struct ErrorContext {
    message: LocalizedText,
    source: Error,
}

impl fmt::Display for ErrorContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}

impl std::error::Error for ErrorContext {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

pub trait LocalizedContext<T> {
    fn localized(self, message: LocalizedText) -> Result<T>
    where
        Self: Sized,
    {
        self.with_localized(|| message)
    }

    fn with_localized(self, message: impl FnOnce() -> LocalizedText) -> Result<T>;
}

impl<T, E: Into<Error>> LocalizedContext<T> for std::result::Result<T, E> {
    fn with_localized(self, message: impl FnOnce() -> LocalizedText) -> Result<T> {
        self.map_err(|source| {
            ErrorContext {
                message: message(),
                source: source.into(),
            }
            .into()
        })
    }
}

impl<T> LocalizedContext<T> for Option<T> {
    fn with_localized(self, message: impl FnOnce() -> LocalizedText) -> Result<T> {
        self.ok_or_else(|| message().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_language_from_desktop_locale() {
        assert_eq!(Language::from_locale("zh_CN.UTF-8"), Language::Chinese);
        assert_eq!(Language::from_locale("zh-Hans"), Language::Chinese);
        assert_eq!(Language::from_locale("en_US.UTF-8"), Language::English);
        assert_eq!(Language::from_locale("fr_FR.UTF-8"), Language::English);
        assert_eq!(Language::from_locale("fr:zh_CN:en"), Language::Chinese);
        assert_eq!(Language::from_locale("fr:en:zh_CN"), Language::English);
    }

    #[test]
    fn explicit_posix_locales_override_lang() {
        let language = |lc_all: &str| {
            Language::system_locale(|key| match key {
                "LC_ALL" => Some(lc_all.into()),
                "LANG" => Some("zh_CN.UTF-8".into()),
                _ => None,
            })
        };
        for locale in ["C", "C.UTF-8", "POSIX"] {
            assert_eq!(language(locale), Language::English);
        }
        assert_eq!(language(""), Language::Chinese);
    }

    #[test]
    fn preserves_localized_context_and_underlying_errors() {
        let result: Result<()> = Err(std::io::Error::other("disk error"))
            .localized(LocalizedText::new("Could not write file", "无法写入文件"))
            .localized(LocalizedText::new("Could not save skill", "无法保存技能"));
        let message = LocalizedText::from_error(&result.unwrap_err());
        assert_eq!(
            message.get(Language::English),
            "Could not save skill: Could not write file: disk error"
        );
        assert_eq!(
            message.get(Language::Chinese),
            "无法保存技能：无法写入文件：disk error"
        );
    }
}
