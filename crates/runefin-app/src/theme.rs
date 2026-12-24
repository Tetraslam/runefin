//! Runefin's bespoke "Screening Room Archive" cinema material system.
//!
//! Combines `rune-ui`'s `ThemeDraft` + `Paint` with `post`-grade floating sheets,
//! eased multi-stop Oklab optical vignette gradients, tactile keycaps, ghost actions,
//! OpenType tabular figures, and 120Hz `motion::SNAPPY` springs.

use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::OnceLock;

use rune::tok::{Family, TextStyle, motion};
use rune::{Color, Cursor, Cx, El, col, el, row, text};
use rune_kit::Kit;
use rune_ui::theme::{
    BadgeStyle, Density, DirectionTheme, Divider, Idiom, LabelInk, LabelStyle, Marker,
    MotionProfile, Paint, Radii, Selection, ShellLayout, SurfaceStyle, TabStyle, ThemeDraft,
    ThemeSpec, TypeVoice, build_kit,
};
use rune_ui::{ShellStyle, Texture, fonts};

pub const GUT: f32 = 8.0;
pub const SERIF: Family = Family::Named("Source Serif 4");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RunefinTheme {
    #[default]
    ScreeningRoom,
    Direction(DirectionTheme),
}

impl RunefinTheme {
    pub fn label(self) -> &'static str {
        match self {
            Self::ScreeningRoom => "Screening Room",
            Self::Direction(d) => d.label(),
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::ScreeningRoom => {
                "Projector-room obsidian, floating cinema sheets, eased film vignettes, warm tungsten live accent."
            }
            Self::Direction(d) => d.summary(),
        }
    }

    pub fn shell(self) -> ShellStyle {
        match self {
            Self::ScreeningRoom => ShellStyle::FloatingPanel,
            Self::Direction(d) => d.recommended_shell(),
        }
    }
}

fn screening_room_spec(dark: bool) -> &'static ThemeSpec {
    static DARK: OnceLock<ThemeSpec> = OnceLock::new();
    static LIGHT: OnceLock<ThemeSpec> = OnceLock::new();

    if dark {
        DARK.get_or_init(|| {
            ThemeDraft::new(true)
                // window stock, sidebar, floating sheet, plate/card, control
                .surfaces(0x09090b, 0x09090b, 0x121215, 0x19191d, 0x222228)
                // warm archival ivory ink, warm tungsten projection amber accent
                .inks(0xefeae1, 0xe5a95e)
                .build_of(
                    SurfaceStyle::StudioLit,
                    0.45,
                    Radii {
                        xs: 3.0,
                        sm: 6.0,
                        md: 8.0,
                        lg: 12.0,
                        xl: 14.0,
                    },
                    false,
                )
                .voice(
                    TypeVoice::new()
                        .display(fonts::SERIF, 600.0, -0.35)
                        .reading(fonts::SERIF, 15.5, 25.0),
                )
                .idiom(
                    Idiom::new()
                        .selection(Selection::Bar)
                        .tab(TabStyle::Underline)
                        .label(LabelStyle::Rule, LabelInk::Muted)
                        .badge(BadgeStyle::Plain)
                        .divider(Divider::Hair)
                        .marker(Marker::Dot),
                )
                .ground(Texture::Grain, 0.028)
                .feel(
                    MotionProfile::Snappy,
                    ShellStyle::FloatingPanel,
                    Density::Standard,
                )
                .build()
        })
    } else {
        LIGHT.get_or_init(|| {
            ThemeDraft::new(false)
                .surfaces(0xe9e5dc, 0xe9e5dc, 0xf7f4ee, 0xfdfcf9, 0xffffff)
                .inks(0x161513, 0xb05a1e)
                .build_of(
                    SurfaceStyle::StudioLit,
                    0.35,
                    Radii {
                        xs: 3.0,
                        sm: 6.0,
                        md: 8.0,
                        lg: 12.0,
                        xl: 14.0,
                    },
                    false,
                )
                .voice(
                    TypeVoice::new()
                        .display(fonts::SERIF, 600.0, -0.35)
                        .reading(fonts::SERIF, 15.5, 25.0),
                )
                .idiom(
                    Idiom::new()
                        .selection(Selection::Bar)
                        .tab(TabStyle::Underline)
                        .label(LabelStyle::Rule, LabelInk::Muted)
                        .badge(BadgeStyle::Plain)
                        .divider(Divider::Hair)
                        .marker(Marker::Dot),
                )
                .ground(Texture::Grain, 0.02)
                .feel(
                    MotionProfile::Snappy,
                    ShellStyle::FloatingPanel,
                    Density::Standard,
                )
                .build()
        })
    }
}

fn screening_room_kit(dark: bool, density: Density) -> &'static Kit {
    static KITS: [[OnceLock<Box<Kit>>; 3]; 2] = [const { [const { OnceLock::new() }; 3] }; 2];
    KITS[usize::from(dark)][density.index()]
        .get_or_init(|| Box::new(build_kit(screening_room_spec(dark), density)))
        .as_ref()
}

pub fn paint_for<S>(cx: &Cx<S>, theme: RunefinTheme, dark: bool, density: Density) -> Paint {
    match theme {
        RunefinTheme::Direction(d) => Paint::from_cx_themed(cx, d, Some(dark), density),
        RunefinTheme::ScreeningRoom => {
            let scale = cx.env().scale.max(1.0);
            let spec = screening_room_spec(dark);
            let mut m = density.metrics();
            m.radii = spec.radii;
            Paint {
                theme: DirectionTheme::EditorialGrandeur,
                spec,
                k: screening_room_kit(dark, density),
                m,
                density,
                hair: 1.0 / scale,
                layout: ShellLayout::measure(cx),
                reduced_motion: cx.is_reduced_motion(),
            }
        }
    }
}

// ---- `post`-grade Typography Helpers (OpenType calt/ss03/tnum) ----

pub fn sans(size: f32, weight: f32, lh: f32) -> TextStyle {
    TextStyle {
        family: Family::Sans,
        line_height: lh,
        features: "'calt' 1, 'ss03' 1",
        ..TextStyle::new(size, weight)
    }
}

pub fn num(size: f32, weight: f32, lh: f32) -> TextStyle {
    TextStyle {
        family: Family::Sans,
        line_height: lh,
        features: "'tnum' 1, 'calt' 1",
        ..TextStyle::new(size, weight)
    }
}

pub fn serif(size: f32, weight: f32, lh: f32) -> TextStyle {
    TextStyle {
        family: SERIF,
        line_height: lh,
        tracking: -0.015,
        ..TextStyle::new(size, weight)
    }
}

pub fn serif_i(size: f32, weight: f32, lh: f32) -> TextStyle {
    TextStyle {
        family: SERIF,
        line_height: lh,
        italic: true,
        ..TextStyle::new(size, weight)
    }
}

pub fn mono(size: f32, weight: f32, lh: f32) -> TextStyle {
    TextStyle {
        family: Family::Mono,
        line_height: lh,
        features: "'tnum' 1",
        ..TextStyle::new(size, weight)
    }
}

// ---- Cinema Material Primitives ----

/// Elevated floating sheet (like `post`'s `sheet(th)`): rounded 12pt, 1px hairline rim, two-layer shadow.
pub fn floating_sheet(p: Paint) -> El {
    let sh = if p.dark() {
        Color::BLACK
    } else {
        Color::srgb(0x1b2030)
    };
    col()
        .fill(p.spec.bg_panel)
        .radius(12.0)
        .border(1.0, p.spec.ink.alpha(if p.dark() { 0.09 } else { 0.10 }))
        .shadow(1.0, 2.0, sh.alpha(if p.dark() { 0.42 } else { 0.05 }))
        .shadow(10.0, 30.0, sh.alpha(if p.dark() { 0.48 } else { 0.07 }))
}

/// Tactile floating popover panel (for in-player Tracks/Audio/Speed/Chapters overlays).
pub fn glass_popover(_p: Paint) -> El {
    col()
        .fill(Color::srgba_u8(14, 14, 17, 236))
        .radius(12.0)
        .border(1.0, Color::WHITE.alpha(0.11))
        .shadow(2.0, 6.0, Color::BLACK.alpha(0.5))
        .shadow(14.0, 36.0, Color::BLACK.alpha(0.65))
}

/// Multi-stop eased vertical vignette that melts a hero/detail backdrop seamlessly into `sheet_bg`.
pub fn hero_vignette_vertical(sheet_bg: Color) -> El {
    el().absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .linear_gradient(
            PI,
            [
                (0.00, sheet_bg.alpha(0.06)),
                (0.28, sheet_bg.alpha(0.14)),
                (0.52, sheet_bg.alpha(0.42)),
                (0.74, sheet_bg.alpha(0.76)),
                (0.90, sheet_bg.alpha(0.95)),
                (1.00, sheet_bg.alpha(1.00)),
            ],
        )
        .a11y_hidden()
}

/// Left-to-right optical scrim keeping hero serif display type razor-sharp while letting artwork breathe on the right.
pub fn hero_vignette_left(sheet_bg: Color) -> El {
    el().absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .linear_gradient(
            FRAC_PI_2,
            [
                (0.00, sheet_bg.alpha(0.86)),
                (0.28, sheet_bg.alpha(0.68)),
                (0.54, sheet_bg.alpha(0.26)),
                (0.80, sheet_bg.alpha(0.04)),
                (1.00, sheet_bg.alpha(0.00)),
            ],
        )
        .a11y_hidden()
}

/// Feathered cinema HUD top gradient (softly dissolves into transparent, never a hard bar).
pub fn hud_top_gradient() -> El {
    let blk = Color::srgb(0x070709);
    el().w_full().linear_gradient(
        PI,
        [
            (0.00, blk.alpha(0.88)),
            (0.45, blk.alpha(0.58)),
            (0.80, blk.alpha(0.18)),
            (1.00, blk.alpha(0.00)),
        ],
    )
}

/// Feathered cinema HUD bottom gradient (softly rises from deep obsidian below the scrub bar).
pub fn hud_bottom_gradient() -> El {
    let blk = Color::srgb(0x070709);
    el().w_full().linear_gradient(
        PI,
        [
            (0.00, blk.alpha(0.00)),
            (0.22, blk.alpha(0.26)),
            (0.55, blk.alpha(0.72)),
            (1.00, blk.alpha(0.94)),
        ],
    )
}

/// Crisp `post`-style keycap badge.
pub fn keycap(label: &str, p: Paint) -> El {
    let (bg, bd) = if p.dark() {
        (p.spec.ink.alpha(0.065), p.spec.ink.alpha(0.15))
    } else {
        (p.spec.bg_card, p.spec.ink.alpha(0.14))
    };
    row()
        .h(18.0)
        .min_w(18.0)
        .px(5.0)
        .radius(5.0)
        .fill(bg)
        .border(1.0, bd)
        .center_y()
        .justify_center()
        .child(
            text(label.to_string())
                .font(mono(10.5, 500.0, 14.0))
                .color(p.muted()),
        )
}

/// Keycap + quiet label hint pair for bottom bars.
pub fn hint_pair(key: &str, label: &str, p: Paint) -> El {
    row().gap(5.0).center_y().child(keycap(key, p)).child(
        text(label.to_string())
            .font(sans(11.5, 450.0, 15.0))
            .color(p.faint()),
    )
}

/// Quiet cinema ghost pill button (no boxed clutter at rest, smooth spring wash on hover).
pub fn ghost_action(
    key: impl Into<String>,
    label: impl Into<String>,
    shortcut: Option<&str>,
    p: Paint,
) -> El {
    let wash = p.spec.ink.alpha(if p.dark() { 0.09 } else { 0.06 });
    let mut r = row()
        .key(key.into())
        .h(30.0)
        .px(10.0)
        .gap(7.0)
        .radius(7.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .motion(motion::SNAPPY)
        .hover_fill(wash)
        .child(
            text(label.into())
                .font(sans(12.5, 500.0, 16.0))
                .color(p.text()),
        );
    if let Some(sc) = shortcut {
        r = r.child(keycap(sc, p));
    }
    r
}

/// Primary warm-ivory / tungsten cinema CTA button with spring hover & subtle lift.
pub fn primary_cta(
    key: impl Into<String>,
    label: impl Into<String>,
    shortcut: Option<&str>,
    p: Paint,
) -> El {
    let bg = if p.dark() {
        Color::srgb(0xf4f0e8)
    } else {
        Color::srgb(0x171614)
    };
    let fg = if p.dark() {
        Color::srgb(0x111113)
    } else {
        Color::srgb(0xfaf8f3)
    };
    let hover = if p.dark() {
        Color::srgb(0xffffff)
    } else {
        Color::srgb(0x282623)
    };
    let mut r = row()
        .key(key.into())
        .h(36.0)
        .px(16.0)
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .motion(motion::SNAPPY)
        .fill(bg)
        .hover_fill(hover)
        .hover_scale(1.015)
        .shadow(
            2.0,
            10.0,
            Color::BLACK.alpha(if p.dark() { 0.45 } else { 0.14 }),
        )
        .child(text(label.into()).font(sans(13.0, 600.0, 16.0)).color(fg));
    if let Some(sc) = shortcut {
        r = r.child(
            row()
                .h(18.0)
                .px(5.0)
                .radius(4.0)
                .fill(fg.alpha(0.12))
                .center_y()
                .child(
                    text(sc.to_string())
                        .font(mono(10.0, 600.0, 13.0))
                        .color(fg.alpha(0.75)),
                ),
        );
    }
    r
}

/// Secondary translucent glass CTA over hero/detail backdrops.
pub fn glass_cta(key: impl Into<String>, label: impl Into<String>, shortcut: Option<&str>) -> El {
    let mut r = row()
        .key(key.into())
        .h(36.0)
        .px(14.0)
        .gap(7.0)
        .radius(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .motion(motion::SNAPPY)
        .fill(Color::WHITE.alpha(0.10))
        .hover_fill(Color::WHITE.alpha(0.18))
        .border(1.0, Color::WHITE.alpha(0.14))
        .child(
            text(label.into())
                .font(sans(13.0, 500.0, 16.0))
                .color(Color::srgb(0xf4f0e8)),
        );
    if let Some(sc) = shortcut {
        r = r.child(
            row()
                .h(18.0)
                .px(5.0)
                .radius(4.0)
                .fill(Color::WHITE.alpha(0.10))
                .center_y()
                .child(
                    text(sc.to_string())
                        .font(mono(10.0, 500.0, 13.0))
                        .color(Color::srgba_u8(240, 236, 228, 185)),
                ),
        );
    }
    r
}

/// Cleans raw scene-release filenames (e.g. `Kung.Fu.Hustle.2004.DUAL.1080p.BluRay.x265-YAWNTiC`
/// or `.Neon.Genesis.Evangelion.Episode.01.`) into crisp human titles without mutating IDs.
pub fn clean_display_title(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('.');
    // Only clean dot-heavy scene strings (3+ dots and no spaces, or leading/trailing dot artifacts).
    let dot_count = trimmed.chars().filter(|&c| c == '.').count();
    let has_spaces = trimmed.contains(' ');
    if dot_count < 2 || (has_spaces && !raw.starts_with('.')) {
        return trimmed.to_string();
    }

    let stop_tokens = [
        "1080p", "2160p", "720p", "480p", "bluray", "bdrip", "webrip", "web-dl", "web", "dual",
        "x265", "x264", "hevc", "h264", "h265", "10bit", "remux", "aac", "flac", "dts", "ddp5",
        "hdr", "dv", "repack", "proper",
    ];
    let mut words = Vec::new();
    for tok in trimmed.split('.') {
        if tok.is_empty() {
            continue;
        }
        let low = tok.to_ascii_lowercase();
        if stop_tokens
            .iter()
            .any(|s| low == *s || low.starts_with(&format!("{s}-")))
        {
            break;
        }
        // Stop at 4-digit year once we already have title words.
        if !words.is_empty()
            && tok.len() == 4
            && tok.chars().all(|c| c.is_ascii_digit())
            && (tok.starts_with("19") || tok.starts_with("20"))
        {
            break;
        }
        words.push(tok);
    }
    if words.is_empty() {
        trimmed.replace('.', " ")
    } else {
        words.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::clean_display_title;

    #[test]
    fn cleans_scene_release_and_dot_wrapped_titles() {
        assert_eq!(
            clean_display_title("Kung.Fu.Hustle.2004.DUAL.1080p.BluRay.x265-YAWNTiC"),
            "Kung Fu Hustle"
        );
        assert_eq!(
            clean_display_title(".Neon.Genesis.Evangelion.Episode.01."),
            "Neon Genesis Evangelion Episode 01"
        );
        assert_eq!(
            clean_display_title("Blade Runner 2049"),
            "Blade Runner 2049"
        );
        assert_eq!(clean_display_title("Mr. Robot"), "Mr. Robot");
    }
}
