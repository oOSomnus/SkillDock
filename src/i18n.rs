//! English and Simplified Chinese user-facing strings and error context.
//!
//! Errors carry both translations through the `anyhow` chain, so one error can
//! be rendered in either language without re-deriving it.

use std::{borrow::Cow, env, fmt};

use anyhow::{Error, Result};

/// A supported interface language.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Language {
    /// English.
    #[default]
    English,
    /// Simplified Chinese.
    Chinese,
}

impl Language {
    /// Detects the language from the desktop locale environment.
    pub fn system() -> Self {
        Self::system_locale(|key| env::var(key).ok())
    }

    /// Picks the first supported entry from the POSIX locale variables in
    /// precedence order (`LC_ALL`, `LC_MESSAGES`, `LANGUAGE`, `LANG`).
    fn system_locale(mut get: impl FnMut(&str) -> Option<String>) -> Self {
        ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"]
            .into_iter()
            .filter_map(&mut get)
            .find_map(|value| Self::supported_locale(&value))
            .unwrap_or_default()
    }

    /// Maps a locale string to a supported language, defaulting to English.
    pub fn from_locale(locale: &str) -> Self {
        Self::supported_locale(locale).unwrap_or_default()
    }

    /// Parses a colon-separated locale list; only the language subtag matters,
    /// so `zh_CN.UTF-8` and `zh-Hans` both select Chinese.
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

    /// Selects the string for this language.
    pub fn text<'a>(self, english: &'a str, chinese: &'a str) -> &'a str {
        match self {
            Self::English => english,
            Self::Chinese => chinese,
        }
    }

    /// Formats a count with an English singular/plural unit and one Chinese
    /// unit (Chinese does not inflect for number).
    pub fn count(self, count: usize, singular: &str, plural: &str, chinese: &str) -> String {
        let unit = self.text(if count == 1 { singular } else { plural }, chinese);
        format!("{count} {unit}")
    }

    /// Stable identifier stored in the database.
    pub(crate) fn key(self) -> &'static str {
        self.text("en", "zh-CN")
    }
}

/// One message with English and Chinese renderings.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct LocalizedText {
    /// Rendered for [`Language::English`].
    english: Cow<'static, str>,
    /// Rendered for [`Language::Chinese`].
    chinese: Cow<'static, str>,
}

impl LocalizedText {
    /// Creates a message from both renderings.
    pub fn new(
        english: impl Into<Cow<'static, str>>,
        chinese: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            english: english.into(),
            chinese: chinese.into(),
        }
    }

    /// Creates a message that reads the same in every language, used for
    /// system errors that have no translation.
    pub fn plain(text: String) -> Self {
        Self::new(text.clone(), text)
    }

    /// Returns the rendering for `language`.
    pub fn get(&self, language: Language) -> &str {
        language.text(&self.english, &self.chinese)
    }

    /// Prefixes both renderings with `prefix`, joining with a language-aware
    /// separator.
    pub fn prefixed(self, prefix: Self) -> Self {
        Self::new(
            format!("{}: {}", prefix.english, self.english),
            format!("{}：{}", prefix.chinese, self.chinese),
        )
    }

    /// Flattens an error and its causes, preserving localized contexts.
    ///
    /// Non-localized causes are repeated verbatim in both languages. The
    /// outermost cause comes first, matching how the chain is read.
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
    /// Displays English; the UI always uses [`LocalizedText::get`] instead.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.english)
    }
}

impl std::error::Error for LocalizedText {}

/// An error with a localized context message, keeping the original cause.
#[derive(Debug)]
struct ErrorContext {
    /// Context shown to the user.
    message: LocalizedText,
    /// Underlying failure.
    source: Error,
}

impl fmt::Display for ErrorContext {
    /// Delegates to the localized message for trait compatibility.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}

impl std::error::Error for ErrorContext {
    /// Exposes the original failure so `anyhow` can walk the full chain.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Adds localized context to errors or converts `None` into a localized error.
pub trait LocalizedContext<T> {
    /// Attaches a pre-built message.
    fn localized(self, message: LocalizedText) -> Result<T>
    where
        Self: Sized,
    {
        self.with_localized(|| message)
    }

    /// Attaches a lazily built message, so formatting only happens on error.
    fn with_localized(self, message: impl FnOnce() -> LocalizedText) -> Result<T>;
}

impl<T, E: Into<Error>> LocalizedContext<T> for std::result::Result<T, E> {
    /// Wraps the error with the formatted context while keeping the cause.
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
    /// Converts `None` into the localized error.
    fn with_localized(self, message: impl FnOnce() -> LocalizedText) -> Result<T> {
        self.ok_or_else(|| message().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Locale parsing recognizes language tags and ignores region/encoding.
    #[test]
    fn selects_language_from_desktop_locale() {
        assert_eq!(Language::from_locale("zh_CN.UTF-8"), Language::Chinese);
        assert_eq!(Language::from_locale("zh-Hans"), Language::Chinese);
        assert_eq!(Language::from_locale("en_US.UTF-8"), Language::English);
        assert_eq!(Language::from_locale("fr_FR.UTF-8"), Language::English);
        assert_eq!(Language::from_locale("fr:zh_CN:en"), Language::Chinese);
        assert_eq!(Language::from_locale("fr:en:zh_CN"), Language::English);
    }

    /// An explicitly set C/POSIX locale overrides a Chinese LANG value.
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

    /// Localized contexts survive nesting while machine details stay verbatim.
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
