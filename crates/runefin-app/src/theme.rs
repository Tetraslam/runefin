//! Runefin's bespoke "Screening Room Archive" ThemeDraft (see `BRIEF.md`),
//! plus optional switching to any of `rune-ui`'s 43 `DirectionTheme`s.

use std::sync::OnceLock;

use rune::Cx;
use rune_kit::Kit;
use rune_ui::theme::{
    BadgeStyle, Density, DirectionTheme, Divider, Idiom, LabelInk, LabelStyle, Marker,
    MotionProfile, Paint, Radii, Selection, ShellLayout, SurfaceStyle, TabStyle, ThemeDraft,
    ThemeSpec, TypeVoice, build_kit,
};
use rune_ui::{ShellStyle, Texture, fonts};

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
                "Projector-room obsidian, serif titles, ruled archival registers, warm tungsten live accent."
            }
            Self::Direction(d) => d.summary(),
        }
    }

    pub fn shell(self) -> ShellStyle {
        match self {
            Self::ScreeningRoom => ShellStyle::FlushHairline,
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
                .surfaces(0x0b0b0c, 0x101012, 0x141416, 0x1a1a1d, 0x222226)
                .inks(0xeeeae2, 0xe5a95e)
                .build_of(
                    SurfaceStyle::TechnicalHairline,
                    0.35,
                    Radii {
                        xs: 2.0,
                        sm: 4.0,
                        md: 6.0,
                        lg: 8.0,
                        xl: 10.0,
                    },
                    false,
                )
                .voice(TypeVoice::new().display(fonts::SERIF, 600.0, -0.3).reading(
                    fonts::SERIF,
                    15.5,
                    25.0,
                ))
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
                    ShellStyle::FlushHairline,
                    Density::Standard,
                )
                .build()
        })
    } else {
        LIGHT.get_or_init(|| {
            ThemeDraft::new(false)
                .surfaces(0xece8df, 0xe6e1d7, 0xf4f1ea, 0xfaf8f3, 0xffffff)
                .inks(0x171614, 0xb05a1e)
                .build_of(
                    SurfaceStyle::TechnicalHairline,
                    0.3,
                    Radii {
                        xs: 2.0,
                        sm: 4.0,
                        md: 6.0,
                        lg: 8.0,
                        xl: 10.0,
                    },
                    false,
                )
                .voice(TypeVoice::new().display(fonts::SERIF, 600.0, -0.3).reading(
                    fonts::SERIF,
                    15.5,
                    25.0,
                ))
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
                    ShellStyle::FlushHairline,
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
