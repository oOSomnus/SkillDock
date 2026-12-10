//! OpenBridge 2.0.0 palette roles mapped to native GPUI surfaces.

use std::sync::Arc;

use gpui::{App, Global, Hsla, Rems, Window, WindowAppearance, px, rems, rgb};
use gpui_component::{Theme, ThemeMode};
use skilldock::library::{Appearance, FontSize};

pub(super) const FONT: &str = "Noto Sans";
pub(super) const CJK_FONT: &str = "Noto Sans CJK SC";
pub(super) const MONO: &str = "DejaVu Sans Mono";

// OpenBridge regular density: a 48 px hit target includes a 32 px visual target.
pub(super) const TARGET: f32 = 48.;
pub(super) const CONTROL: f32 = 32.;
pub(super) const CHECK: f32 = 24.;
pub(super) const RADIUS: f32 = 6.;
pub(super) const INPUT_RADIUS: f32 = 4.;
pub(super) const BODY: f32 = 16.;
pub(super) const CAPTION: f32 = 12.;
pub(super) const TITLE: f32 = 24.;

pub(super) struct Palette {
    pub canvas: u32,           // --container-background-color
    pub sidebar: u32,          // --container-section-color
    pub surface: u32,          // --container-global-color
    pub input_surface: u32,    // --normal-enabled-background-color
    pub ink: u32,              // --element-active-color
    pub muted: u32,            // --element-neutral-color
    pub line: u32,             // --border-divider-color
    pub input_border: u32,     // --element-inactive-color
    pub accent: u32,           // --on-amplified-active-color
    pub focus: u32,            // --border-focus-color
    pub primary: u32,          // --raised-enabled-background-color
    pub primary_outline: u32,  // --raised-enabled-border-color
    pub primary_hover: u32,    // --raised-hover-background-color
    pub primary_active: u32,   // --raised-pressed-background-color
    pub on_primary: u32,       // --on-raised-active-color
    pub selection: u32,        // --amplified-enabled-background-color
    pub selection_hover: u32,  // --amplified-hover-background-color
    pub selection_active: u32, // --amplified-pressed-background-color
    pub selection_border: u32, // --amplified-enabled-border-color
    pub hover: u32,            // --normal-hover-background-color
    pub pressed: u32,          // --normal-pressed-background-color
    pub flat_hover: (u32, f32),
    pub flat_pressed: (u32, f32),
    pub checked: u32,         // --selected-enabled-background-color
    pub on_checked: u32,      // --on-selected-active-color
    pub warning: u32,         // --base-orange-600
    pub warning_surface: u32, // --base-orange-050
    pub danger: u32,          // --base-red-600
}

const BRIGHT: Palette = Palette {
    canvas: 0xfcfcfc,
    sidebar: 0xf2f2f2,
    surface: 0xfcfcfc,
    input_surface: 0xffffff,
    ink: 0x000000,
    muted: 0x232323,
    line: 0x888888,
    input_border: 0x343434,
    accent: 0x021228,
    focus: 0x072346,
    primary: 0x072346,
    primary_outline: 0x021228,
    primary_hover: 0x021228,
    primary_active: 0x0f3461,
    on_primary: 0xffffff,
    selection: 0xc0d6f2,
    selection_hover: 0x9cbde8,
    selection_active: 0x598acb,
    selection_border: 0x598acb,
    hover: 0xd3d3d3,
    pressed: 0xbababa,
    flat_hover: (0xd3d3d3, 1.),
    flat_pressed: (0xbababa, 1.),
    checked: 0x20508b,
    on_checked: 0xffffff,
    warning: 0x3c1a00,
    warning_surface: 0xebceb7,
    danger: 0x42131a,
};

const DAY: Palette = Palette {
    canvas: 0xf7f7f7,
    sidebar: 0xf0f0f0,
    surface: 0xfcfcfc,
    input_surface: 0xffffff,
    ink: 0x1f1f1f,
    muted: 0x535353,
    line: 0xdddddd,
    input_border: 0x707070,
    accent: 0x1d3c67,
    focus: 0x4271b3,
    primary: 0x1d3c67,
    primary_outline: 0x152f53,
    primary_hover: 0x152f53,
    primary_active: 0x0c203a,
    on_primary: 0xe4eefd,
    selection: 0xe4eefd,
    selection_hover: 0xcadefc,
    selection_active: 0xb2cff9,
    selection_border: 0xb2cff9,
    hover: 0xf0f0f0,
    pressed: 0xdddddd,
    flat_hover: (0x000000, 0.04),
    flat_pressed: (0x000000, 0.10),
    checked: 0x2d548b,
    on_checked: 0xffffff,
    warning: 0x5b3100,
    warning_surface: 0xf9ece1,
    danger: 0x622929,
};

const DUSK: Palette = Palette {
    canvas: 0x1a1a1a,
    sidebar: 0x212121,
    surface: 0x292929,
    input_surface: 0x404040,
    ink: 0xf7f7f7,
    muted: 0xbcbcbc,
    line: 0x404040,
    input_border: 0x8e8e8e,
    accent: 0xa9d1ff,
    focus: 0x80aeea,
    primary: 0x91bffb,
    primary_outline: 0xa9d1ff,
    primary_hover: 0xa9d1ff,
    primary_active: 0x80aeea,
    on_primary: 0x202a37,
    selection: 0x283545,
    selection_hover: 0x283545,
    selection_active: 0x314155,
    selection_border: 0x3b4f69,
    hover: 0x4d4d4d,
    pressed: 0x5b5b5b,
    flat_hover: (0xffffff, 0.03),
    flat_pressed: (0xffffff, 0.08),
    checked: 0x506e95,
    on_checked: 0xffffff,
    warning: 0xf5c593,
    warning_surface: 0x33271a,
    danger: 0xffbeb7,
};

const NIGHT: Palette = Palette {
    canvas: 0x000000,
    sidebar: 0x000000,
    surface: 0x000000,
    input_surface: 0x000000,
    ink: 0xeaa75e,
    muted: 0xc78842,
    line: 0x271b10,
    input_border: 0x9c6a34,
    accent: 0x58c8a2,
    focus: 0x2c8366,
    primary: 0x271b10,
    primary_outline: 0x48341f,
    primary_hover: 0x271b10,
    primary_active: 0x271b10,
    on_primary: 0xeaa75e,
    selection: 0x09140f,
    selection_hover: 0x09140f,
    selection_active: 0x09140f,
    selection_border: 0x10211a,
    hover: 0x000000,
    pressed: 0x000000,
    flat_hover: (0xe6af70, 0.),
    flat_pressed: (0xe6af70, 0.),
    checked: 0x10211a,
    on_checked: 0x58c8a2,
    warning: 0xeaa75e,
    warning_surface: 0x191109,
    danger: 0xfa98ac,
};

struct CurrentPalette(&'static Palette);
impl Global for CurrentPalette {}

impl Palette {
    pub fn current(cx: &App) -> &'static Self {
        cx.global::<CurrentPalette>().0
    }
}

pub(super) fn color(value: u32) -> Hsla {
    rgb(value).into()
}

fn resolve(preference: Appearance, system: WindowAppearance) -> (ThemeMode, &'static Palette) {
    match preference {
        Appearance::System if ThemeMode::from(system) == ThemeMode::Dark => {
            (ThemeMode::Dark, &DUSK)
        }
        Appearance::System | Appearance::Light => (ThemeMode::Light, &DAY),
        Appearance::Bright => (ThemeMode::Light, &BRIGHT),
        Appearance::Dark => (ThemeMode::Dark, &DUSK),
        Appearance::Night => (ThemeMode::Dark, &NIGHT),
    }
}

/// Apply the same semantic palette and type scale to SkillDock and its GPUI widgets.
pub(super) fn apply(
    preference: Appearance,
    font_size: FontSize,
    window: &mut Window,
    cx: &mut App,
) {
    let (mode, palette) = resolve(preference, window.appearance());
    Theme::change(mode, None, cx);
    cx.set_global(CurrentPalette(palette));

    let theme = Theme::global_mut(cx);
    theme.font_family = FONT.into();
    theme.mono_font_family = MONO.into();
    theme.radius = px(INPUT_RADIUS);
    theme.shadow = false;

    theme.background = color(palette.canvas);
    theme.foreground = color(palette.ink);
    theme.border = color(palette.line);
    theme.title_bar = color(palette.surface);
    theme.title_bar_border = color(palette.line);
    theme.sidebar = color(palette.sidebar);
    theme.sidebar_border = color(palette.line);
    theme.sidebar_foreground = color(palette.ink);
    theme.popover = color(palette.surface);
    theme.popover_foreground = color(palette.ink);
    theme.accent = color(palette.selection);
    theme.accent_foreground = color(palette.accent);
    theme.input = color(palette.input_border);
    theme.danger = color(palette.warning_surface);
    theme.danger_foreground = color(palette.danger);
    theme.ring = color(palette.focus);
    theme.caret = color(palette.accent);
    theme.selection = color(palette.selection);
    theme.primary = color(palette.primary);
    theme.primary_hover = color(palette.primary_hover);
    theme.primary_active = color(palette.primary_active);
    theme.primary_foreground = color(palette.on_primary);
    theme.secondary = color(palette.sidebar);
    theme.secondary_hover = color(palette.hover);
    theme.secondary_active = color(palette.selection);
    theme.secondary_foreground = color(palette.ink);
    theme.muted = color(palette.sidebar);
    theme.muted_foreground = color(palette.muted);
    theme.list_active = color(palette.selection);
    theme.list_hover = color(palette.hover);
    theme.link = color(palette.accent);
    theme.link_hover = color(palette.accent);
    theme.link_active = color(palette.accent);
    theme.scrollbar_thumb = color(palette.input_border);
    theme.scrollbar_thumb_hover = color(palette.accent);

    let editor = &mut Arc::make_mut(&mut theme.highlight_theme).style;
    editor.editor_background = Some(color(palette.surface));
    editor.editor_foreground = Some(color(palette.ink));
    apply_font_size(font_size, window, cx);
}

/// Sets the interface type scale; `Root` re-applies it as the window rem size.
pub(super) fn apply_font_size(font_size: FontSize, window: &mut Window, cx: &mut App) {
    let size = px(f32::from(font_size.pixels()));
    let theme = Theme::global_mut(cx);
    theme.font_size = size;
    theme.mono_font_size = font_rem(13.).to_pixels(size);
    window.refresh();
}

/// A rem length that keeps its default-pixel proportion at every type size.
pub(super) fn font_rem(default_px: f32) -> Rems {
    rems(default_px / BODY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: u32) -> f64 {
        [16, 8, 0]
            .into_iter()
            .zip([0.2126, 0.7152, 0.0722])
            .map(|(shift, weight)| {
                let channel = f64::from((color >> shift) & 0xff) / 255.;
                let linear = if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                };
                weight * linear
            })
            .sum()
    }

    fn contrast(foreground: u32, background: u32) -> f64 {
        let a = luminance(foreground);
        let b = luminance(background);
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_and_interactive_boundaries_meet_minimum_contrast() {
        for (name, p) in [
            ("Bright", BRIGHT),
            ("Day", DAY),
            ("Dusk", DUSK),
            ("Night", NIGHT),
        ] {
            let text = [
                (p.ink, p.canvas),
                (p.muted, p.sidebar),
                (p.muted, p.input_surface),
                (p.muted, p.selection),
                (p.warning, p.warning_surface),
                (p.warning, p.selection),
                (p.danger, p.warning_surface),
                (p.on_primary, p.primary),
                (p.on_primary, p.primary_hover),
                (p.on_primary, p.primary_active),
                (p.accent, p.selection),
                (p.accent, p.selection_hover),
                (p.accent, p.selection_active),
                (p.on_checked, p.checked),
            ];
            let boundaries = [
                (p.focus, p.canvas),
                (p.focus, p.sidebar),
                (p.input_border, p.input_surface),
                (p.input_border, p.sidebar),
            ];
            for (pairs, minimum) in [(&text[..], 4.5), (&boundaries[..], 3.)] {
                for &(foreground, background) in pairs {
                    let ratio = contrast(foreground, background);
                    assert!(
                        ratio >= minimum,
                        "{name} {foreground:06x}/{background:06x}: {ratio:.2}"
                    );
                }
            }
        }
    }
}
