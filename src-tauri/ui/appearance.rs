//! Appearance: resolving the theme palette from settings and applying it to
//! the Slint `Theme` global and window properties.
use super::platform::system_prefers_dark;

use crate::{AppWindow, TabsHidden, Theme};
use slint::ComponentHandle;

// A resolved palette that the Slint Theme global is populated from.
#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub(crate) ink: slint::Color,
    pub(crate) body: slint::Color,
    pub(crate) muted: slint::Color,
    pub(crate) faint: slint::Color,
    pub(crate) line: slint::Color,
    pub(crate) canvas: slint::Color,
    pub(crate) surface: slint::Color,
    pub(crate) sidebar: slint::Color,
    pub(crate) accent: slint::Color,
    pub(crate) accent_strong: slint::Color,
    pub(crate) accent_soft: slint::Color,
    pub(crate) danger: slint::Color,
    pub(crate) bubble_in: slint::Color,
    pub(crate) bubble_out: slint::Color,
    pub(crate) hover: slint::Color,
    pub(crate) selection: slint::Color,
}

pub(crate) fn rgb(r: u8, g: u8, b: u8) -> slint::Color {
    slint::Color::from_rgb_u8(r, g, b)
}

// Resolve "system" to a concrete light/dark choice using the OS.
pub(crate) fn resolve_theme(theme: &str) -> bool {
    match theme {
        "dark" => true,
        "light" => false,
        _ => system_prefers_dark(),
    }
}

pub(crate) fn palette_for(theme: &str, accent: &str) -> Palette {
    palette_for_inner(theme, accent)
}

pub(crate) fn palette_for_hc(theme: &str, accent: &str, high_contrast: bool) -> Palette {
    if !high_contrast {
        return palette_for(theme, accent);
    }
    let mut palette = palette_for_inner(theme, accent);
    if high_contrast {
        let dark = resolve_theme(theme);
        if dark {
            palette.muted = rgb(203, 213, 225);
            palette.faint = rgb(226, 232, 240);
            palette.line = rgb(100, 116, 139);
        } else {
            palette.ink = rgb(0, 0, 0);
            palette.body = rgb(15, 23, 42);
            palette.muted = rgb(51, 65, 85);
            palette.faint = rgb(71, 85, 105);
            palette.line = rgb(148, 163, 184);
        }
    }
    palette
}

/// Accent ramp for one user-selectable accent name.
///
/// Light surfaces need deep accents for contrast, dark surfaces need brighter
/// accents for readability, and white-on-accent text (bubbles, buttons, badges)
/// always uses `bubble` so it clears WCAG AA in both themes.
#[derive(Clone, Copy)]
pub(crate) struct AccentTone {
    pub(crate) light: slint::Color,
    pub(crate) light_strong: slint::Color,
    pub(crate) dark: slint::Color,
    pub(crate) dark_strong: slint::Color,
    pub(crate) bubble: slint::Color,
    pub(crate) soft_light: slint::Color,
    pub(crate) soft_dark: slint::Color,
}

pub(crate) fn accent_tone(accent: &str) -> AccentTone {
    match accent {
        "teal" => AccentTone {
            light: rgb(15, 139, 130),
            light_strong: rgb(11, 111, 104),
            dark: rgb(63, 201, 188),
            dark_strong: rgb(98, 220, 208),
            bubble: rgb(10, 122, 114),
            soft_light: rgb(224, 245, 241),
            soft_dark: rgb(12, 62, 58),
        },
        "rose" => AccentTone {
            light: rgb(214, 47, 89),
            light_strong: rgb(176, 30, 70),
            dark: rgb(255, 128, 158),
            dark_strong: rgb(255, 160, 182),
            bubble: rgb(194, 34, 82),
            soft_light: rgb(253, 232, 238),
            soft_dark: rgb(76, 18, 34),
        },
        "amber" => AccentTone {
            light: rgb(201, 111, 10),
            light_strong: rgb(165, 87, 6),
            dark: rgb(247, 169, 66),
            dark_strong: rgb(255, 192, 112),
            bubble: rgb(168, 84, 6),
            soft_light: rgb(253, 242, 219),
            soft_dark: rgb(66, 34, 8),
        },
        _ => AccentTone {
            light: rgb(47, 91, 234),
            light_strong: rgb(35, 70, 199),
            dark: rgb(124, 149, 255),
            dark_strong: rgb(150, 171, 255),
            bubble: rgb(42, 82, 222),
            soft_light: rgb(232, 237, 252),
            soft_dark: rgb(27, 38, 80),
        },
    }
}

pub(crate) fn palette_for_inner(theme: &str, accent: &str) -> Palette {
    // `system` follows the OS light/dark preference.
    let dark = resolve_theme(theme);
    let tone = accent_tone(accent);
    let (accent, accent_strong, accent_soft) = if dark {
        (tone.dark, tone.dark_strong, tone.soft_dark)
    } else {
        (tone.light, tone.light_strong, tone.soft_light)
    };
    if dark {
        // Warm charcoal surfaces keep long chat sessions comfortable while
        // staying distinct from the usual blue-slate template look.
        Palette {
            ink: rgb(241, 238, 231),
            body: rgb(205, 201, 192),
            muted: rgb(155, 153, 147),
            faint: rgb(112, 113, 118),
            line: rgb(43, 46, 52),
            canvas: rgb(15, 17, 21),
            surface: rgb(23, 25, 30),
            sidebar: rgb(18, 20, 24),
            accent,
            accent_strong,
            accent_soft,
            danger: rgb(248, 113, 113),
            bubble_in: rgb(29, 32, 38),
            bubble_out: tone.bubble,
            hover: rgb(31, 34, 40),
            selection: rgb(38, 42, 50),
        }
    } else {
        // Porcelain paper palette: warm neutrals with deep ink text.
        Palette {
            ink: rgb(20, 24, 31),
            body: rgb(63, 71, 84),
            muted: rgb(102, 112, 133),
            faint: rgb(152, 162, 179),
            line: rgb(231, 226, 216),
            canvas: rgb(244, 241, 234),
            surface: rgb(255, 254, 250),
            sidebar: rgb(250, 248, 243),
            accent,
            accent_strong,
            accent_soft,
            danger: rgb(180, 35, 24),
            bubble_in: rgb(255, 254, 250),
            bubble_out: tone.bubble,
            hover: rgb(242, 238, 230),
            selection: rgb(236, 232, 222),
        }
    }
}

/// Right-to-left layout is exclusively an Arabic-locale behaviour.
pub(crate) fn locale_is_rtl(locale: &str) -> bool {
    locale == "ar"
}

pub(crate) fn font_family(name: &str) -> String {
    match name {
        "segoe" => "Segoe UI Variable Text".to_owned(),
        "serif" => "Georgia".to_owned(),
        "mono" => "Cascadia Mono".to_owned(),
        _ => "Segoe UI Variable Text".to_owned(),
    }
}

// The chat pane backdrop color for the selected global wallpaper. Solid tints
// stand in for the richer gradients the old webview drew.
pub(crate) fn wallpaper_color(name: &str, dark: bool) -> slint::Color {
    match name {
        "aurora" => {
            if dark {
                rgb(0x0A, 0x2B, 0x38)
            } else {
                rgb(0x0E, 0x3A, 0x4E)
            }
        }
        "dusk" => {
            if dark {
                rgb(0x2B, 0x1A, 0x33)
            } else {
                rgb(0x3B, 0x28, 0x3E)
            }
        }
        "paper" => {
            if dark {
                rgb(0x1C, 0x19, 0x15)
            } else {
                rgb(0xF5, 0xF0, 0xE6)
            }
        }
        "dots" | "grid" => {
            if dark {
                rgb(0x16, 0x19, 0x1F)
            } else {
                rgb(0xEF, 0xEC, 0xE5)
            }
        }
        _ => {
            if dark {
                rgb(15, 17, 21)
            } else {
                rgb(245, 242, 235)
            }
        }
    }
}

pub(crate) fn apply_appearance(
    ui: &AppWindow,
    settings: &rustgram::local_data::appearance::AppearanceSettings,
) {
    // @tr() bindings read the bundled catalog; switch it before updating text.
    let _ = slint::select_bundled_translation(if locale_is_rtl(&settings.locale) {
        "ar"
    } else {
        "en"
    });
    let dark = resolve_theme(&settings.theme);
    let palette = palette_for_hc(&settings.theme, &settings.accent, settings.high_contrast);
    let theme = ui.global::<Theme>();
    theme.set_ink(palette.ink);
    theme.set_body(palette.body);
    theme.set_muted(palette.muted);
    theme.set_faint(palette.faint);
    theme.set_line(palette.line);
    theme.set_canvas(palette.canvas);
    theme.set_surface(palette.surface);
    theme.set_sidebar(palette.sidebar);
    theme.set_accent(palette.accent);
    theme.set_accent_strong(palette.accent_strong);
    theme.set_accent_soft(palette.accent_soft);
    theme.set_danger(palette.danger);
    theme.set_bubble_in(palette.bubble_in);
    theme.set_bubble_out(palette.bubble_out);
    theme.set_hover(palette.hover);
    theme.set_selection(palette.selection);
    theme.set_font(font_family(&settings.ui_font).into());
    theme.set_scale((settings.font_scale as f32 / 100.0).clamp(0.8, 1.4));
    theme.set_bubble_radius(if settings.bubble_style == "square" {
        8.0
    } else {
        16.0
    });
    theme.set_chat_font(font_family(&settings.chat_font).into());
    theme.set_chat_font_size(settings.chat_font_size as f32);
    theme.set_wallpaper(wallpaper_color(&settings.global_wallpaper, dark));
    ui.set_theme_mode(settings.theme.clone().into());
    ui.set_accent_name(settings.accent.clone().into());
    ui.set_bubble_style(settings.bubble_style.clone().into());
    ui.set_chat_font_name(settings.chat_font.clone().into());
    ui.set_chat_font_size(settings.chat_font_size as i32);
    ui.set_wallpaper_name(settings.global_wallpaper.clone().into());
    ui.set_icon_pack_name(settings.icon_pack.clone().into());
    ui.set_locale_name(settings.locale.clone().into());
    // Arabic mirrors the layout (see AppWindow.rtl); the locale is the source of truth.
    theme.set_rtl(locale_is_rtl(&settings.locale));
    {
        let hidden = &settings.hidden_tabs;
        let has = |name: &str| hidden.iter().any(|tab| tab == name);
        ui.set_hidden_tabs_state(TabsHidden {
            all: has("All"),
            unread: has("Unread"),
            users: has("Users"),
            groups: has("Groups"),
            channels: has("Channels"),
            bots: has("Bots"),
            favorites: has("Favorites"),
            admin: has("Admin"),
            archived: has("Archive"),
        });
    }
    theme.set_reduce_motion(settings.reduced_motion);
    ui.set_ui_font_name(settings.ui_font.clone().into());
    ui.set_font_scale_value(settings.font_scale as i32);
    ui.set_reduce_motion_name(settings.reduced_motion);
    ui.set_high_contrast_name(settings.high_contrast);
    ui.set_desktop_notifications(settings.desktop_notifications);
    ui.set_show_chat_counter(settings.show_chat_counter);
    ui.set_sidebar_density_name(settings.sidebar_density.clone().into());
    ui.set_check_style_name(settings.check_style.clone().into());
    ui.set_chat_sort_name(settings.chat_sort.clone().into());
}
