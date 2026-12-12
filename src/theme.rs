//! Centralized theme/style module for BetterWinRAR.
//!
//! One role-based palette per theme (neutral background, elevated
//! toolbar/header surface, 1px dividers, a single muted-blue accent),
//! plus the shared spacing scale used across the whole UI. Dark themes:
//! "Midnight" (true black) and "Dark"; light themes: "Light" and
//! "WinRAR" (classic silver). All four share the same muted-blue accent
//! hue so switching themes never changes the brand colour family.

use egui::{Color32, Context, Stroke};

/// Spacing scale (px): everything pads/spaces on this 8/12 rhythm.
pub const SPACE_XS: f32 = 4.0;
pub const SPACE_SM: f32 = 8.0;
pub const SPACE_MD: f32 = 12.0;
pub const SPACE_LG: f32 = 16.0;

/// File-list metrics.
pub const ROW_HEIGHT: f32 = 32.0;
pub const HEADER_HEIGHT: f32 = 32.0;

/// Role-based colour palette for one theme.
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Main window/list background (neutral).
    pub bg: Color32,
    /// Elevated surface: toolbar, menus, headers, tab strip.
    pub surface: Color32,
    /// Raised panels/windows/dialogs.
    pub window: Color32,
    /// Text inputs and the striped-row tint.
    pub extreme: Color32,
    pub faint: Color32,
    pub text: Color32,
    /// Single muted-blue accent (selection, links, primary button).
    pub accent: Color32,
    pub widget_inactive: Color32,
    pub widget_hovered: Color32,
    /// 1px dividers / widget outlines.
    pub divider: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// The one muted blue used by every theme (slightly deeper on light
/// backgrounds for contrast, same hue family).
const ACCENT_DARK: Color32 = rgb(74, 124, 196);
const ACCENT_LIGHT: Color32 = rgb(62, 111, 176);

pub fn palette(mode: &str) -> Palette {
    match mode {
        "Dark" => Palette {
            dark: true,
            bg: rgb(24, 26, 31),
            surface: rgb(31, 34, 41),
            window: rgb(36, 39, 47),
            extreme: rgb(17, 19, 23),
            faint: rgb(29, 32, 38),
            text: rgb(231, 234, 239),
            accent: ACCENT_DARK,
            widget_inactive: rgb(41, 45, 54),
            widget_hovered: rgb(52, 58, 70),
            divider: rgb(62, 68, 80),
        },
        "Light" => Palette {
            dark: false,
            bg: rgb(242, 243, 245),
            surface: rgb(255, 255, 255),
            window: rgb(255, 255, 255),
            extreme: rgb(255, 255, 255),
            faint: rgb(230, 232, 236),
            text: rgb(31, 36, 43),
            accent: ACCENT_LIGHT,
            widget_inactive: rgb(233, 235, 239),
            widget_hovered: rgb(219, 234, 254),
            divider: rgb(201, 207, 216),
        },
        "WinRAR" => Palette {
            dark: false,
            bg: rgb(238, 234, 222),
            surface: rgb(247, 244, 236),
            window: rgb(250, 248, 242),
            extreme: rgb(255, 255, 255),
            faint: rgb(231, 226, 210),
            text: rgb(32, 29, 23),
            accent: ACCENT_LIGHT,
            widget_inactive: rgb(232, 228, 214),
            widget_hovered: rgb(222, 231, 245),
            divider: rgb(192, 184, 162),
        },
        // "Midnight" - true-black dark (default for fresh installs)
        _ => Palette {
            dark: true,
            bg: rgb(13, 15, 18),
            surface: rgb(20, 23, 28),
            window: rgb(24, 27, 34),
            extreme: rgb(9, 10, 13),
            faint: rgb(18, 21, 26),
            text: rgb(233, 236, 241),
            accent: ACCENT_DARK,
            widget_inactive: rgb(30, 34, 42),
            widget_hovered: rgb(42, 48, 60),
            divider: rgb(54, 59, 70),
        },
    }
}

/// Apply a theme (palette + shared spacing/typography scale) to `ctx`.
pub fn apply(ctx: &Context, mode: &str) {
    let p = palette(mode);
    let mut style = egui::Style::default();
    style.visuals = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let v = &mut style.visuals;
    v.panel_fill = p.bg;
    v.faint_bg_color = p.faint;
    v.window_fill = p.window;
    v.extreme_bg_color = p.extreme;
    v.code_bg_color = p.extreme;
    v.selection.bg_fill = p.accent;
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    v.hyperlink_color = p.accent;
    v.override_text_color = Some(p.text);
    // 1px dividers everywhere outlines are drawn
    let divider = Stroke::new(1.0_f32, p.divider);
    v.widgets.noninteractive.bg_fill = p.surface;
    v.widgets.noninteractive.bg_stroke = divider;
    v.widgets.noninteractive.fg_stroke = divider;
    v.widgets.inactive.bg_fill = p.widget_inactive;
    v.widgets.inactive.bg_stroke = divider;
    v.widgets.hovered.bg_fill = p.widget_hovered;
    v.widgets.hovered.bg_stroke = divider;
    v.widgets.active.bg_fill = p.accent;
    v.widgets.active.bg_stroke = divider;
    v.widgets.open.bg_fill = p.widget_hovered;
    v.widgets.open.bg_stroke = divider;
    // Striped table rows alternate faint/surface: the table body sits on
    // extreme_bg, so faint must differ from it (handled per-palette above).
    // Spacing scale: 8px item rhythm, 12px button/window padding.
    style.spacing.item_spacing = egui::vec2(SPACE_SM, SPACE_SM);
    style.spacing.button_padding = egui::vec2(SPACE_MD, 6.0);
    style.spacing.window_margin = egui::Margin::same(SPACE_MD);
    style.spacing.menu_width = 260.0;
    ctx.set_style(style);
}
