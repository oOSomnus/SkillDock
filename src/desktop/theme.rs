use std::sync::Arc;

use gpui::{App, Hsla, Window, WindowAppearance, px, rgb};
use gpui_component::{Theme, ThemeMode};
use skilldock::library::Appearance;

pub(super) const FONT: &str = "Noto Sans CJK SC";
pub(super) const MONO: &str = "DejaVu Sans Mono";

pub(super) struct Palette {
    pub canvas: u32,
    pub sidebar: u32,
    pub surface: u32,
    pub ink: u32,
    pub muted: u32,
    pub line: u32,
    pub input_border: u32,
    pub accent: u32,
    pub primary: u32,
    pub primary_hover: u32,
    pub on_primary: u32,
    pub selection: u32,
    pub hover: u32,
    pub warning: u32,
    pub warning_surface: u32,
}

const LIGHT: Palette = Palette {
    canvas: 0xf7f8fc,
    sidebar: 0xecf0f8,
    surface: 0xffffff,
    ink: 0x171c2e,
    muted: 0x515d76,
    line: 0xd6dced,
    input_border: 0x818da8,
    accent: 0x4037b8,
    primary: 0x4940c8,
    primary_hover: 0x3c34af,
    on_primary: 0xffffff,
    selection: 0xdfe4ff,
    hover: 0xe2e7f6,
    warning: 0x85470e,
    warning_surface: 0xffefdc,
};

const DARK: Palette = Palette {
    canvas: 0x151929,
    sidebar: 0x101421,
    surface: 0x1b2032,
    ink: 0xeff1fb,
    muted: 0xa6b1ce,
    line: 0x333c55,
    input_border: 0x697796,
    accent: 0xb7beff,
    primary: 0xa5aaff,
    primary_hover: 0xbfc4ff,
    on_primary: 0x171a35,
    selection: 0x2d365e,
    hover: 0x282f47,
    warning: 0xf3bb80,
    warning_surface: 0x372a20,
};

impl Palette {
    pub fn current(cx: &App) -> &'static Self {
        Self::for_mode(Theme::global(cx).mode)
    }

    const fn for_mode(mode: ThemeMode) -> &'static Self {
        match mode {
            ThemeMode::Light => &LIGHT,
            ThemeMode::Dark => &DARK,
        }
    }
}

pub(super) fn color(value: u32) -> Hsla {
    rgb(value).into()
}

fn mode_for(preference: Appearance, system: WindowAppearance) -> ThemeMode {
    match preference {
        Appearance::System => system.into(),
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    }
}

pub(super) fn apply(preference: Appearance, window: &mut Window, cx: &mut App) {
    let mode = mode_for(preference, window.appearance());
    Theme::change(mode, None, cx);

    let palette = Palette::for_mode(mode);
    let theme = Theme::global_mut(cx);
    theme.font_family = FONT.into();
    theme.font_size = px(14.);
    theme.mono_font_family = MONO.into();
    theme.radius = px(6.);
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
    theme.ring = color(palette.accent);
    theme.caret = color(palette.accent);
    theme.selection = color(palette.selection);
    theme.primary = color(palette.primary);
    theme.primary_hover = color(palette.primary_hover);
    theme.primary_active = color(palette.primary_hover);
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
    window.refresh();
}
