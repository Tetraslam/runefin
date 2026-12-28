//! Runefin's bespoke "Screening Room Archive" cinema material system.
//!
//! Combines `rune-ui`'s `ThemeDraft` + `Paint` with `post`-grade floating sheets,
//! eased multi-stop Oklab optical vignette gradients, tactile keycaps, ghost actions,
//! OpenType tabular figures, and 120Hz `motion::SNAPPY` springs.

use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::OnceLock;

use rune::tok::{Family, TextStyle, motion};
use rune::{Color, Cursor, Cx, El, LocalTime, Shadow, col, el, row, text};
use rune_kit::Kit;
use rune_ui::theme::{
    BadgeStyle, Density, DirectionTheme, Divider, Idiom, LabelInk, LabelStyle, Marker,
    MotionProfile, Paint, Radii, Selection, ShellLayout, SurfaceStyle, TabStyle, ThemeDraft,
    ThemeSpec, TypeVoice, build_kit,
};
use rune_ui::{ShellStyle, Texture, fonts};

pub const GUT: f32 = 8.0;
pub const SERIF: Family = Family::Named("Source Serif 4");
/// Corner radius of a raised sheet or popover.
pub const SHEET_RADIUS: f32 = 10.0;
const PAPER_SHADOW: u32 = 0x2a2118;
const RADII: Radii = Radii {
    xs: 2.0,
    sm: 4.0,
    md: 6.0,
    lg: 8.0,
    xl: 10.0,
};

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
                .surfaces(0x0b0b0c, 0x101012, 0x141416, 0x1a1a1d, 0x222226)
                // warm archival ivory ink, warm tungsten projection amber accent
                .inks(0xeeeae2, 0xe5a95e)
                .quiet_inks(0x9e9a91, 0x807c74)
                .shadow(0x000000)
                .build_of(SurfaceStyle::TechnicalHairline, 0.45, RADII, false)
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
                .ground(Texture::Grain, 0.025)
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
                .surfaces(0xece8df, 0xe6e1d7, 0xf4f1ea, 0xfaf8f3, 0xffffff)
                // burnt amber, dark enough for 4.5:1 on every surface above
                .inks(0x171614, 0x9f4d18)
                // muted ink clears 5.5:1 on every surface above
                .quiet_inks(0x5a554d, 0x79736a)
                .shadow(PAPER_SHADOW)
                .build_of(SurfaceStyle::TechnicalHairline, 0.35, RADII, false)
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
                .ground(Texture::Grain, 0.025)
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
                renderer: cx.renderer_kind(),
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
        features: "'tnum' 1, 'calt' 1, 'ss03' 1",
        ..TextStyle::new(size, weight)
    }
}

pub fn serif(size: f32, weight: f32, lh: f32) -> TextStyle {
    TextStyle {
        family: SERIF,
        line_height: lh,
        tracking: -0.015 * size,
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

fn drop_layer(c: Color, (y, blur, spread, a): (f32, f32, f32, f32)) -> Shadow {
    Shadow {
        y,
        blur,
        spread,
        color: c.alpha(a),
        ..Shadow::default()
    }
}

fn inset(y: f32, blur: f32, color: Color) -> Shadow {
    Shadow {
        y,
        blur,
        color,
        inset: true,
        ..Shadow::default()
    }
}

fn cover() -> El {
    el().absolute(0.0, 0.0).w_full().h_full().a11y_hidden()
}

fn sheet_shade(dark: bool) -> Color {
    if dark {
        Color::BLACK
    } else {
        Color::srgb(PAPER_SHADOW)
    }
}

/// The filled box that casts a sheet's contact, middle and far shadows. Never clip it: the clip
/// takes the shadow too. Clip the content inside it with [`clipped_content`].
pub fn shadow_carrier(p: Paint) -> El {
    let c = sheet_shade(p.dark());
    let layers = if p.dark() {
        [
            (1.0, 2.0, 0.0, 0.42),
            (8.0, 20.0, -4.0, 0.36),
            (20.0, 48.0, -12.0, 0.52),
        ]
    } else {
        [
            (1.0, 2.0, 0.0, 0.07),
            (6.0, 16.0, -4.0, 0.08),
            (18.0, 40.0, -12.0, 0.14),
        ]
    };
    layers.into_iter().fold(
        col().radius(SHEET_RADIUS).fill(p.spec.bg_panel),
        |sheet, layer| sheet.box_shadow(drop_layer(c, layer)),
    )
}

/// Rounds off `content` inside a [`shadow_carrier`] or an artwork plate.
pub fn clipped_content(radius: f32, content: El) -> El {
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .clip_rounded(radius)
        .child(content)
}

fn sheet_rim(sheet: El, p: Paint) -> El {
    let shade = sheet_shade(p.dark());
    let (top, bottom, light, low) = if p.dark() {
        (
            Color::WHITE.alpha(0.13),
            Color::WHITE.alpha(0.055),
            Color::WHITE.alpha(0.045),
            shade.alpha(0.22),
        )
    } else {
        (
            shade.alpha(0.07),
            shade.alpha(0.15),
            Color::WHITE.alpha(0.90),
            shade.alpha(0.035),
        )
    };
    sheet
        .border_gradient(p.hair, top, bottom)
        .box_shadow(inset(p.hair, 0.0, light))
        .box_shadow(inset(-p.hair, 0.0, low))
}

/// Raised sheet: layered shadow and a lit hairline rim. Its children are not clipped; use
/// [`raised_sheet`] when content reaches the corners.
pub fn floating_sheet(p: Paint) -> El {
    sheet_rim(shadow_carrier(p), p)
}

/// Raised sheet around edge-to-edge content: unclipped shadow, clipped content, rim on top.
pub fn raised_sheet(p: Paint, content: El) -> El {
    shadow_carrier(p)
        .child(clipped_content(SHEET_RADIUS, content))
        .child(sheet_rim(cover().radius(SHEET_RADIUS), p))
}

/// Top-lit bevel for an artwork plate. Add it as the last child, above the raster.
pub fn specular_rim(radius: f32, hair: f32) -> El {
    cover()
        .radius(radius)
        .border_gradient(hair, Color::WHITE.alpha(0.26), Color::WHITE.alpha(0.07))
        .box_shadow(inset(hair, 1.0, Color::WHITE.alpha(0.14)))
        .box_shadow(inset(-2.0, 3.0, Color::BLACK.alpha(0.30)))
}

/// `(stop, share of peak alpha)` for the ambient spill.
const GLOW_STOPS: [(f32, f32); 4] = [(0.0, 1.0), (0.35, 0.62), (0.70, 0.18), (1.0, 0.0)];

fn glow_peak(tint: Color, dark: bool) -> Color {
    let c = crate::ambient::tone(tint, dark);
    c.alpha(c.a * if dark { 0.18 } else { 0.10 })
}

/// Artwork light spilling behind a hero, detail or peek panel. Colours spring in Oklab.
///
/// Keep it mounted under a stable key and pass `tint.alpha(0.0)` to fade it out. Under reduced
/// motion chain `.motion(Spring::NONE)`; to move the source, chain another `.radial_gradient`.
pub fn ambient_glow_layer(tint: Color, dark: bool) -> El {
    let peak = glow_peak(tint, dark);
    cover().motion(motion::DRIFT).radial_gradient(
        [0.72, 0.35],
        [620.0, 380.0],
        GLOW_STOPS.map(|(at, share)| (at, peak.alpha(peak.a * share))),
    )
}

/// Tactile floating popover panel (for in-player Tracks/Audio/Speed/Chapters overlays).
/// Dark in both themes, since it floats over film.
pub fn glass_popover(p: Paint) -> El {
    col()
        .fill(Color::srgba_u8(14, 14, 17, 236))
        .radius(SHEET_RADIUS)
        .border_gradient(p.hair, Color::WHITE.alpha(0.20), Color::WHITE.alpha(0.07))
        .box_shadow(drop_layer(Color::BLACK, (2.0, 6.0, 0.0, 0.42)))
        .box_shadow(drop_layer(Color::BLACK, (18.0, 44.0, -8.0, 0.62)))
}

/// `(stop, sheet alpha)`, top to bottom. Paper veils art far more than obsidian does, so its upper
/// half stays nearly clear. Both land solid on the sheet.
const fn vertical_stops(dark: bool) -> [(f32, f32); 6] {
    if dark {
        [
            (0.00, 0.06),
            (0.28, 0.14),
            (0.52, 0.42),
            (0.74, 0.76),
            (0.90, 0.95),
            (1.00, 1.00),
        ]
    } else {
        [
            (0.00, 0.00),
            (0.28, 0.03),
            (0.52, 0.20),
            (0.74, 0.62),
            (0.90, 0.93),
            (1.00, 1.00),
        ]
    }
}

/// `(stop, sheet alpha)`, left to right. Paper is denser under the copy, since dark ink has to
/// survive dark film, then clears quickly over the picture.
const fn left_stops(dark: bool) -> [(f32, f32); 5] {
    if dark {
        [
            (0.00, 0.86),
            (0.28, 0.68),
            (0.54, 0.26),
            (0.80, 0.04),
            (1.00, 0.00),
        ]
    } else {
        [
            (0.00, 0.92),
            (0.30, 0.84),
            (0.52, 0.60),
            (0.70, 0.16),
            (1.00, 0.00),
        ]
    }
}

fn is_dark_sheet(sheet_bg: Color) -> bool {
    rune_ui::color::luminance(sheet_bg) < 0.18
}

/// Multi-stop eased vertical vignette that melts a hero/detail backdrop seamlessly into `sheet_bg`.
/// The curve follows the sheet's own lightness, so any direction theme lands on its own panel.
pub fn hero_vignette_vertical(sheet_bg: Color) -> El {
    let stops = vertical_stops(is_dark_sheet(sheet_bg));
    cover().linear_gradient(PI, stops.map(|(at, a)| (at, sheet_bg.alpha(a))))
}

/// [`hero_vignette_vertical`] onto the Screening Room panel. Other themes must pass their panel.
pub fn hero_vignette_vertical_for(dark: bool) -> El {
    hero_vignette_vertical(screening_room_spec(dark).bg_panel)
}

/// Left-to-right optical scrim keeping hero serif display type razor-sharp while letting artwork
/// breathe on the right. The curve follows the sheet's own lightness.
pub fn hero_vignette_left(sheet_bg: Color) -> El {
    let stops = left_stops(is_dark_sheet(sheet_bg));
    cover().linear_gradient(FRAC_PI_2, stops.map(|(at, a)| (at, sheet_bg.alpha(a))))
}

/// [`hero_vignette_left`] onto the Screening Room panel. Other themes must pass their panel.
pub fn hero_vignette_left_for(dark: bool) -> El {
    hero_vignette_left(screening_room_spec(dark).bg_panel)
}

/// `p.divider()` under its own key, for parents that hold more than one.
pub fn divider_keyed(p: &Paint, key: impl Into<String>) -> El {
    p.divider().key(key.into())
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
            .color(p.muted()),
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
    // The modal restores the last focused element. Give pointer-opened forms an opener too.
    if matches!(r.key_ref(), Some("admin-new-key" | "admin-new-user")) {
        r = r
            .focusable(true)
            .focus_on_press()
            .focus_ring(2.0, 2.0, p.spec.accent)
            .focus_ring_always();
    }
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
                        .font(mono(10.0, 500.0, 13.0))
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

/// "ends at 10:42 PM" in local time for `remaining_secs` of playback starting now, to the nearest
/// minute. Empty when the remaining time is unknown or under a second.
pub fn ends_at_label(remaining_secs: f64) -> String {
    let now = chrono::Utc::now().timestamp_millis();
    finish_ms(now, remaining_secs)
        .map(|ms| clock_label(LocalTime::at(ms)))
        .unwrap_or_default()
}

/// Finish instant in epoch milliseconds, rounded to the nearest minute.
fn finish_ms(now_ms: i64, remaining_secs: f64) -> Option<i64> {
    if !remaining_secs.is_finite() || remaining_secs < 1.0 {
        return None;
    }
    now_ms
        .checked_add((remaining_secs * 1000.0).round() as i64)?
        .checked_add(30_000)?
        .div_euclid(60_000)
        .checked_mul(60_000)
}

fn clock_label(t: LocalTime) -> String {
    let half = if t.hour < 12 { "AM" } else { "PM" };
    let hour = match t.hour % 12 {
        0 => 12,
        h => h,
    };
    format!("ends at {hour}:{:02} {half}", t.minute)
}

/// Tokens that only appear in the technical tail of a release name.
const STRONG_TAGS: [&str; 26] = [
    "2160p", "1080p", "1080i", "720p", "480p", "bluray", "blu-ray", "bdrip", "webrip", "web-dl",
    "webdl", "hdtv", "x265", "x264", "hevc", "h264", "h265", "av1", "10bit", "remux", "aac",
    "flac", "dts", "ddp5", "ddp", "eac3",
];
/// Tokens that are also ordinary words: dropped only directly before a strong tag.
const WEAK_TAGS: [&str; 6] = ["dual", "web", "hdr", "dv", "repack", "proper"];

/// `tok` is one of `tags`, alone or followed by a `-GROUP` suffix.
fn is_tag(tok: &str, tags: &[&str]) -> bool {
    let low = tok.to_ascii_lowercase();
    tags.iter().any(|tag| {
        low.strip_prefix(tag)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    })
}

fn is_release_year(tok: &str) -> bool {
    use chrono::Datelike;
    tok.len() == 4
        && tok.bytes().all(|b| b.is_ascii_digit())
        && tok
            .parse::<i32>()
            .is_ok_and(|y| (1888..=chrono::Utc::now().year() + 1).contains(&y))
}

/// Number of an `E05` or `S01E05` token.
fn episode_code(tok: &str) -> Option<u32> {
    let digits = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    let up = tok.to_ascii_uppercase();
    if let Some(n) = up.strip_prefix('E') {
        return digits(n);
    }
    let (season, episode) = up.strip_prefix('S')?.split_once('E')?;
    digits(season)?;
    digits(episode)
}

fn is_invisible(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c, '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
}

/// Splits `name` as a release filename, or `None` when nothing proves it is one.
fn release_tokens(name: &str) -> Option<Vec<&str>> {
    if name.contains(char::is_whitespace) {
        return None;
    }
    let count = |sep| name.matches(sep).count();
    let (dots, bars) = (count('.'), count('_'));
    let sep = match (dots >= 2, bars >= 3) {
        (true, true) if bars > dots => '_',
        (true, _) => '.',
        (false, true) => '_',
        (false, false) => return None,
    };
    let tokens: Vec<&str> = name.split(sep).filter(|t| !t.is_empty()).collect();
    if tokens.len() < 3 || tokens.iter().all(|t| t.chars().count() == 1) {
        return None;
    }
    let wrapped = name.starts_with(sep) && name.ends_with(sep);
    let tagged = tokens[1..].iter().any(|t| is_tag(t, &STRONG_TAGS));
    let coded = tokens
        .iter()
        .any(|t| t.starts_with(['s', 'S']) && episode_code(t).is_some())
        || tokens.windows(2).any(|w| {
            w[0].eq_ignore_ascii_case("episode") && w[1].bytes().all(|b| b.is_ascii_digit())
        });
    (wrapped || tagged || coded).then_some(tokens)
}

/// Turns release filenames (`Kung.Fu.Hustle.2004.DUAL.1080p.BluRay.x265-YAWNTiC`,
/// `.Neon.Genesis.Evangelion.Episode.01.`) into readable titles. Anything not provably a release
/// name keeps its punctuation: `Your Name.` and `eps1.0_hellofriend.mov` are real titles.
pub fn clean_display_title(raw: &str) -> String {
    let title = raw.trim();
    if title.chars().all(is_invisible) {
        return "Untitled".to_string();
    }
    let Some(mut tokens) = release_tokens(title) else {
        return title.to_string();
    };
    if let Some(cut) = (1..tokens.len()).find(|&i| is_tag(tokens[i], &STRONG_TAGS)) {
        tokens.truncate(cut);
        while tokens.len() > 1 && is_tag(tokens[tokens.len() - 1], &WEAK_TAGS) {
            tokens.pop();
        }
        if tokens.len() > 1 && is_release_year(tokens[tokens.len() - 1]) {
            tokens.pop();
        }
    }
    tokens.join(" ")
}

/// [`clean_display_title`] for an episode shown under its series: also drops a repeated series
/// name and episode code. `number` fills in only when the server sent no usable label.
/// YouTube items are not episodes; do not pass them here.
pub fn clean_episode_title(raw: &str, series: Option<&str>, number: Option<i32>) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().all(is_invisible) {
        return number.map_or_else(|| "Untitled".to_string(), |n| format!("Episode {n}"));
    }
    let title = clean_display_title(raw);
    let release = release_tokens(trimmed).is_some();
    let edge = |c: char| matches!(c, ' ' | '-' | '\u{2013}' | ':');

    let prefix = series.map(str::trim).filter(|s| !s.is_empty());
    let tail = prefix.and_then(|series| {
        let head = title.get(..series.len())?;
        let rest = &title[series.len()..];
        let body = rest.trim_matches(edge);
        // "House vs. God" opens with its series name but is prose: a plain space only separates
        // in a release name or before an episode code.
        let separated = rest.starts_with(':')
            || rest.starts_with(" -")
            || rest.starts_with(" \u{2013}")
            || (rest.starts_with(' ')
                && (release || body.split(' ').next().and_then(episode_code).is_some()));
        (head.eq_ignore_ascii_case(series) && separated && !body.is_empty()).then_some(body)
    });
    let body = tail.unwrap_or(&title);

    let (first, rest) = body.split_once(' ').unwrap_or((body, ""));
    // A bare "E3" is only a code once the series name before it is gone.
    if let Some(n) = episode_code(first)
        && (tail.is_some() || first.starts_with(['s', 'S']))
    {
        let rest = rest.trim_matches(edge);
        return if rest.is_empty() {
            format!("Episode {n}")
        } else {
            rest.to_string()
        };
    }
    if release {
        let low = body.to_ascii_lowercase();
        let digits = low.split_once('v').map_or(low.as_str(), |(n, version)| {
            if !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()) {
                n
            } else {
                ""
            }
        });
        if digits.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = digits.parse::<u32>()
        {
            return format!("Episode {n}");
        }
    }
    body.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune_ui::theme::contrast;

    /// Every library title the previous cleaner damaged.
    const REAL_TITLES: [&str; 32] = [
        "eps1.0_hellofriend.mov",
        "eps1.1_ones-and-zer0es.mpeg",
        "eps1.2_d3bug.mkv",
        "eps1.3_da3m0ns.mp4",
        "eps1.4_3xpl0its.wmv",
        "eps1.5_br4ve-trave1er.asf",
        "eps1.6_v1ew-s0urce.flv",
        "eps1.7_wh1ter0se.m4v",
        "eps1.8_m1rr0r1ng.qt",
        "eps1.9_zer0-day.avi",
        "eps2.1_k3rnel-pan1c.ksd",
        "eps2.2_init_1.asec",
        "eps2.3_logic-b0mb.hc",
        "eps2.4_m4ster-s1ave.aes",
        "eps2.5_h4ndshake.sme",
        "eps2.6_succ3ss0r.p12",
        "eps2.7_init_5.fve",
        "eps2.8_h1dden-pr0cess.axx",
        "eps2.9_pyth0n-pt1.p7z",
        "eps2.9_pyth0n-pt2.p7z",
        "eps3.0_power-saver-mode.h",
        "eps3.1_undo.gz",
        "eps3.2_legacy.so",
        "eps3.3_metadata.par2",
        "eps3.4_runtime-error.r00",
        "eps3.5_kill-process.inc",
        "eps3.6_fredrick+tanya.chk",
        "eps3.7_dont-delete-me.ko",
        "eps3.8_stage3.torrent",
        "Your Name.",
        "Yuri saved my life.",
        "I Liked the Pixels...",
    ];

    #[test]
    fn real_titles_keep_their_punctuation() {
        let others = [
            "eps2.0_unm4sk-pt1.tc / eps2.0_unm4sk-pt2.tc",
            "Mr. Robot",
            "S.W.A.T.",
            "House vs. God",
            "The First Time...!",
            "Episode #2.13",
            "Blade Runner 2049",
            "...",
        ];
        for title in REAL_TITLES.into_iter().chain(others) {
            assert_eq!(clean_display_title(title), title);
            assert_eq!(
                clean_episode_title(title, Some("Mr. Robot"), Some(4)),
                title
            );
        }
        assert_eq!(
            clean_episode_title("House vs. God", Some("House"), Some(19)),
            "House vs. God"
        );
    }

    #[test]
    fn release_names_become_titles() {
        for (raw, want) in [
            (
                "Kung.Fu.Hustle.2004.DUAL.1080p.BluRay.x265-YAWNTiC",
                "Kung Fu Hustle",
            ),
            ("Blade.Runner.2049.2017.1080p", "Blade Runner 2049"),
            ("Blade.Runner.2049.1080p.WEB-DL", "Blade Runner 2049"),
            ("2012.1080p.BluRay", "2012"),
            ("Charlottes.Web.2006.WEB.H264-GRP", "Charlottes Web"),
            ("The_Dark_Web_Story_720p", "The Dark Web Story"),
            (
                ".Neon.Genesis.Evangelion.Episode.01.",
                "Neon Genesis Evangelion Episode 01",
            ),
            (
                ".Neon.Genesis.Evangelion.Episode.21",
                "Neon Genesis Evangelion Episode 21",
            ),
        ] {
            assert_eq!(clean_display_title(raw), want);
        }
        assert_eq!(clean_display_title("\u{200E}"), "Untitled");
        assert_eq!(clean_display_title("  "), "Untitled");
    }

    #[test]
    fn episodes_drop_the_series_and_code() {
        for (raw, series, number, want) in [
            (
                ".Neon.Genesis.Evangelion.Episode.01.",
                "Neon Genesis Evangelion",
                None,
                "Episode 01",
            ),
            (
                "_Puella_Magi_Madoka_Magica_-_01v2_",
                "Puella Magi Madoka Magica",
                Some(1080),
                "Episode 1",
            ),
            (
                "Rascal.Does.Not.Dream.of.Bunny.Girl.Senpai.S05E13.No.Dreams.of.Santa.Claus",
                "Rascal Does Not Dream of Bunny Girl Senpai",
                Some(13),
                "No Dreams of Santa Claus",
            ),
            (
                "Serial Experiments Lain E01 Weird",
                "Serial Experiments Lain",
                Some(1),
                "Weird",
            ),
            ("House S01E05", "House", None, "Episode 5"),
            ("\u{200E}", "House", Some(7), "Episode 7"),
            ("E3 Showcase", "House", None, "E3 Showcase"),
            ("\u{00E9}t\u{00E9}", "abc", None, "\u{00E9}t\u{00E9}"),
        ] {
            assert_eq!(clean_episode_title(raw, Some(series), number), want);
        }
    }

    #[test]
    fn finish_times_round_and_format() {
        let label =
            |now, secs| finish_ms(now, secs).map(|ms| clock_label(LocalTime::at_offset(ms, 0)));
        let hour = 3_600_000;
        assert_eq!(label(22 * hour, 2520.0).unwrap(), "ends at 10:42 PM");
        assert_eq!(label(23 * hour, 3600.0).unwrap(), "ends at 12:00 AM");
        assert_eq!(label(11 * hour, 3600.0).unwrap(), "ends at 12:00 PM");
        assert_eq!(label(9 * hour, 29.0).unwrap(), "ends at 9:00 AM");
        assert_eq!(label(9 * hour, 30.0).unwrap(), "ends at 9:01 AM");
        for bad in [f64::NAN, f64::INFINITY, -5.0, 0.0, 0.9, f64::MAX] {
            assert_eq!(finish_ms(1, bad), None, "{bad}");
        }
        assert_eq!(ends_at_label(0.0), "");
        assert!(ends_at_label(60.0).starts_with("ends at "));
    }

    #[test]
    fn accent_and_copy_pass_wcag_on_every_surface() {
        for dark in [true, false] {
            let t = screening_room_spec(dark);
            if dark {
                assert!(contrast(t.ink_muted, t.bg_panel) >= 6.5);
            }
            for bg in [
                t.bg_window,
                t.bg_sidebar,
                t.bg_panel,
                t.bg_card,
                t.bg_control,
            ] {
                for ink in [t.accent, t.accent_ink, t.ink, t.ink_muted] {
                    let ratio = contrast(ink, bg);
                    assert!(
                        ratio >= 4.5,
                        "dark={dark} {} on {}: {ratio}",
                        ink.hex(),
                        bg.hex()
                    );
                }
                // `hint_pair` labels are small, so they hold a higher floor.
                let hint = contrast(t.ink_muted, bg);
                assert!(
                    hint >= 5.5,
                    "dark={dark} hint {} on {}: {hint}",
                    t.ink_muted.hex(),
                    bg.hex()
                );
            }
        }
    }

    #[test]
    fn hero_vignettes_pick_their_curve_from_the_sheet() {
        for dark in [true, false] {
            assert_eq!(is_dark_sheet(screening_room_spec(dark).bg_panel), dark);
        }
    }

    #[test]
    fn copy_stays_legible_at_the_peak_of_any_glow() {
        for dark in [true, false] {
            let t = screening_room_spec(dark);
            for deg in 0..360 {
                let h = (deg as f32).to_radians();
                for step in 0..=10 {
                    let c = 0.02 * step as f32;
                    let tint = Color::from_oklab_mapped([0.62, c * h.cos(), c * h.sin(), 1.0]);
                    let peak = glow_peak(tint, dark);
                    for a in 0..=20 {
                        let lit = rune_ui::color::mix_srgb(
                            t.bg_panel,
                            peak.alpha(1.0),
                            peak.a * a as f32 / 20.0,
                        );
                        for ink in [t.ink, t.ink_muted] {
                            let ratio = contrast(ink, lit);
                            assert!(ratio >= 4.5, "dark={dark} hue={deg} c={c} a={a}: {ratio}");
                        }
                    }
                }
            }
        }
    }
}
