//! Core library for SkillDock: discovery, localization, storage, and the
//! operations that manage skill packages and tool links.
//!
//! The desktop feature adds the GPUI application on top of these modules.

pub mod discovery;
pub mod i18n;
pub mod library;

mod journal;
mod package;
