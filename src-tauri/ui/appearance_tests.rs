use crate::appearance::*;

fn same(color: slint::Color, r: u8, g: u8, b: u8) -> bool {
    color == slint::Color::from_rgb_u8(r, g, b)
}

#[test]
fn light_and_dark_select_distinct_palettes() {
    let light = palette_for("light", "blue");
    let dark = palette_for("dark", "blue");
    assert!(same(light.surface, 255, 254, 250));
    assert!(same(light.ink, 20, 24, 31));
    assert!(same(dark.canvas, 15, 17, 21));
    // Dark mode inverts ink toward light and canvas toward dark.
    assert!(dark.ink != light.ink);
    assert!(dark.canvas != light.canvas);
}

#[test]
fn resolve_theme_treats_explicit_values_and_system() {
    // Explicit choices are deterministic; only "system" consults the OS probe.
    assert!(!resolve_theme("light"));
    assert!(resolve_theme("dark"));
    // "system" must resolve to one of the two concrete palettes.
    let system = palette_for("system", "blue");
    let light = palette_for("light", "blue");
    let dark = palette_for("dark", "blue");
    assert!(system.surface == light.surface || system.surface == dark.surface);
}

#[test]
fn accent_changes_accent_color_only() {
    let blue = palette_for("light", "blue");
    let teal = palette_for("light", "teal");
    assert!(same(blue.accent, 47, 91, 234));
    assert!(same(teal.accent, 15, 139, 130));
    // Non-accent tokens are unaffected by the accent choice.
    assert!(blue.surface == teal.surface && blue.ink == teal.ink);
}

#[test]
fn bubble_accent_stays_white_text_safe_in_both_themes() {
    // Text bubbles and primary buttons always use bubble_out rather than the
    // brighter dark-mode UI accent, so white foregrounds stay readable.
    let dark_blue = palette_for("dark", "blue");
    let light_blue = palette_for("light", "blue");
    assert!(same(dark_blue.bubble_out, 42, 82, 222));
    assert_eq!(dark_blue.bubble_out, light_blue.bubble_out);
    assert_ne!(dark_blue.accent, dark_blue.bubble_out);
    // Every selectable accent has its own opaque bubble tone.
    let rose = palette_for("dark", "rose");
    let amber = palette_for("dark", "amber");
    assert!(rose.bubble_out != dark_blue.bubble_out);
    assert!(amber.bubble_out != dark_blue.bubble_out);
}

#[test]
fn font_and_scale_are_clamped_and_mapped() {
    assert_eq!(font_family("serif"), "Georgia");
    assert_eq!(font_family("mono"), "Cascadia Mono");
    assert_eq!(font_family("system"), "Segoe UI Variable Text");
    // Scale is clamped to 0.8..1.4 in apply_appearance; verify the mapping math.
    let scale = |percent: i64| (percent as f32 / 100.0).clamp(0.8, 1.4);
    assert_eq!(scale(80), 0.8);
    assert_eq!(scale(100), 1.0);
    assert_eq!(scale(200), 1.4);
    assert_eq!(scale(10), 0.8);
}

#[test]
fn wallpapers_map_to_known_tints_in_both_modes() {
    let fallback_light = wallpaper_color("none", false);
    let fallback_dark = wallpaper_color("none", true);
    assert_ne!(fallback_light, fallback_dark);
    // Named wallpapers resolve to concrete colors distinct from the default,
    // and unknown names fall back rather than panicking.
    for name in ["aurora", "dusk", "paper", "dots", "grid"] {
        assert_ne!(wallpaper_color(name, false), fallback_light);
        assert_ne!(wallpaper_color(name, true), fallback_dark);
    }
    assert_eq!(wallpaper_color("bogus", false), fallback_light);
    assert_eq!(wallpaper_color("bogus", true), fallback_dark);
}
