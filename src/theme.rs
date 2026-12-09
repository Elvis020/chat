//! Shared semantic colors, carried over from Gitflow: quiet chrome frames a brighter
//! content surface, and tints carry state so color is never the only signal.
use gpui::*;
use gpui_component::{Theme, ThemeMode};
use std::cell::RefCell;

use crate::settings::{AppearanceMode, LightThemePreset, ThemePreset};

/// The platform's own interface font, used as fallback when Geist is absent.
pub const SYSTEM_UI: &str = ".SystemUIFont";
pub const DEFAULT_MONO: &str = "Menlo";
/// Preferred default pairing across all sections when installed.
pub const PREFERRED_UI: &str = "Geist";
pub const PREFERRED_MONO: &str = "Geist Mono";
pub const UI_SIZE: f32 = 13.;
pub const MONO_SIZE: f32 = 12.;

thread_local! {
    /// The interface and code fonts. Kept here rather than passed around because
    /// views read them deep inside list closures that have no `App` to ask;
    /// everything that draws runs on the one UI thread.
    static TYPOGRAPHY: RefCell<(SharedString, SharedString, f32, f32)> =
        RefCell::new((SYSTEM_UI.into(), DEFAULT_MONO.into(), UI_SIZE, MONO_SIZE));
    static DEFAULT_FONTS: std::cell::Cell<Option<(&'static str, &'static str)>> =
        const { std::cell::Cell::new(None) };
}

/// Resolve the default `(ui, mono)` font families for this machine, preferring
/// Geist and Geist Mono when installed and falling back to system defaults.
pub fn default_fonts(cx: &App) -> (&'static str, &'static str) {
    if let Some(pair) = DEFAULT_FONTS.get() {
        return pair;
    }
    let names = cx.text_system().all_font_names();
    let ui = if names.iter().any(|n| n == PREFERRED_UI) { PREFERRED_UI } else { SYSTEM_UI };
    let mono = if names.iter().any(|n| n == PREFERRED_MONO) { PREFERRED_MONO } else { DEFAULT_MONO };
    let pair = (ui, mono);
    DEFAULT_FONTS.set(Some(pair));
    pair
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Plain code, in One Dark's or One Light's foreground.
    pub code: u32,
    pub background: u32,
    pub chrome: u32,
    pub panel: u32,
    pub border: u32,
    pub row_border: u32,
    pub text: u32,
    pub muted: u32,
    pub quiet: u32,
    pub blue: u32,
    pub green: u32,
    pub amber: u32,
    /// Work in progress: a project whose agent is running.
    pub orange: u32,
    pub red: u32,
    pub selected: u32,
    pub hover: u32,
    pub primary_text: u32,
    pub blue_tint: u32,
    pub green_tint: u32,
    pub amber_tint: u32,
    pub red_tint: u32,
    pub popover: u32,
    /// Dims the window behind a dialog.
    pub scrim: u32,
    pub popover_hover: u32,
    pub popover_border: u32,
    /// Large areas of state color (usage meters), lighter than the text colors in light mode.
    pub fill_blue: u32,
    pub fill_amber: u32,
    pub fill_red: u32,
    /// Project colors for the rail, cycled per project.
    pub lanes: [u32; 8],
}
impl Global for Palette {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThemeConfig {
    pub mode: AppearanceMode,
    pub dark_preset: ThemePreset,
    pub light_preset: LightThemePreset,
}
impl Global for ThemeConfig {}

impl Palette {
    pub fn dark(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::DraculaSoft => Self {
                dark: true,
                code: 0xf8f8f2,
                background: 0x282a36,
                chrome: 0x31333f,
                panel: 0x343440,
                border: 0x434656,
                row_border: 0x3a3d4a,
                text: 0xf8f8f2,
                muted: 0xa4a9bc,
                quiet: 0x727890,
                blue: 0xbd93f9,
                green: 0x50fa7b,
                amber: 0xf1fa8c,
                orange: 0xffb86c,
                red: 0xff5555,
                selected: 0x3f424b,
                hover: 0x383a47,
                primary_text: 0x1e1f29,
                blue_tint: 0x38314d,
                green_tint: 0x283e35,
                amber_tint: 0x3f3e30,
                red_tint: 0x452b35,
                popover: 0x343644,
                scrim: 0x00000066,
                popover_hover: 0x3f4250,
                popover_border: 0x4b4e60,
                fill_blue: 0xbd93f9,
                fill_amber: 0xffb86c,
                fill_red: 0xff5555,
                lanes: [
                    0xbd93f9, 0x8be9fd, 0x50fa7b, 0xffb86c, 0xff79c6, 0xf1fa8c, 0xff5555,
                    0xa48bf0,
                ],
            },
            ThemePreset::Ink => Self {
                dark: true,
                code: 0xe6e4dc,
                background: 0x1b201e,
                chrome: 0x212725,
                panel: 0x242b28,
                border: 0x343d39,
                row_border: 0x2b3330,
                text: 0xeceae4,
                muted: 0x9ca6a1,
                quiet: 0x6e7873,
                blue: 0x8db5a3,
                green: 0x82c496,
                amber: 0xd9ba78,
                orange: 0xd99262,
                red: 0xd97575,
                selected: 0x2c3632,
                hover: 0x27302c,
                primary_text: 0x181d1b,
                blue_tint: 0x26352f,
                green_tint: 0x23362a,
                amber_tint: 0x383224,
                red_tint: 0x3b2626,
                popover: 0x252c29,
                scrim: 0x00000073,
                popover_hover: 0x2f3834,
                popover_border: 0x3c4742,
                fill_blue: 0x8db5a3,
                fill_amber: 0xd9ba78,
                fill_red: 0xd97575,
                lanes: [
                    0x8db5a3, 0x9db8c9, 0x82c496, 0xd9ba78, 0xd99262, 0xb8a3c9, 0xd97575,
                    0xa4b58d,
                ],
            },
            ThemePreset::CatppuccinMocha => Self {
                dark: true,
                code: 0xcdd6f4,
                background: 0x1e1e2e,
                chrome: 0x181825,
                panel: 0x262637,
                border: 0x3b3d52,
                row_border: 0x313244,
                text: 0xcdd6f4,
                muted: 0xa6adc8,
                quiet: 0x7f849c,
                blue: 0x89b4fa,
                green: 0xa6e3a1,
                amber: 0xf9e2af,
                orange: 0xfab387,
                red: 0xf38ba8,
                selected: 0x313244,
                hover: 0x2a2b3d,
                primary_text: 0x11111b,
                blue_tint: 0x26314a,
                green_tint: 0x25382e,
                amber_tint: 0x3d382d,
                red_tint: 0x3f2834,
                popover: 0x262637,
                scrim: 0x0000006e,
                popover_hover: 0x313244,
                popover_border: 0x45475a,
                fill_blue: 0x89b4fa,
                fill_amber: 0xf9e2af,
                fill_red: 0xf38ba8,
                lanes: [
                    0x89b4fa, 0xcba6f7, 0xa6e3a1, 0xfab387, 0xf38ba8, 0x94e2d5, 0xf9e2af,
                    0xb4befe,
                ],
            },
            ThemePreset::TokyoNight => Self {
                dark: true,
                code: 0xc0caf5,
                background: 0x1a1b26,
                chrome: 0x16161e,
                panel: 0x24283b,
                border: 0x363b54,
                row_border: 0x292e42,
                text: 0xc0caf5,
                muted: 0x9aa5ce,
                quiet: 0x687094,
                blue: 0x7aa2f7,
                green: 0x9ece6a,
                amber: 0xe0af68,
                orange: 0xff9e64,
                red: 0xf7768e,
                selected: 0x283457,
                hover: 0x24283b,
                primary_text: 0x15161e,
                blue_tint: 0x222c47,
                green_tint: 0x253328,
                amber_tint: 0x383024,
                red_tint: 0x3b232e,
                popover: 0x222536,
                scrim: 0x00000070,
                popover_hover: 0x2c3147,
                popover_border: 0x3b4261,
                fill_blue: 0x7aa2f7,
                fill_amber: 0xe0af68,
                fill_red: 0xf7768e,
                lanes: [
                    0x7aa2f7, 0xbb9af7, 0x9ece6a, 0xe0af68, 0xf7768e, 0x7dcfff, 0xff9e64,
                    0x73daca,
                ],
            },
            ThemePreset::GruvboxDark => Self {
                dark: true,
                code: 0xebdbb2,
                background: 0x282828,
                chrome: 0x1d2021,
                panel: 0x32302f,
                border: 0x504945,
                row_border: 0x3c3836,
                text: 0xebdbb2,
                muted: 0xbdae93,
                quiet: 0x928374,
                blue: 0x83a598,
                green: 0xb8bb26,
                amber: 0xfabd2f,
                orange: 0xfe8019,
                red: 0xfb4934,
                selected: 0x3c3836,
                hover: 0x353230,
                primary_text: 0x1d2021,
                blue_tint: 0x2e3936,
                green_tint: 0x363925,
                amber_tint: 0x423823,
                red_tint: 0x452825,
                popover: 0x32302f,
                scrim: 0x0000006b,
                popover_hover: 0x3c3836,
                popover_border: 0x504945,
                fill_blue: 0x83a598,
                fill_amber: 0xfabd2f,
                fill_red: 0xfb4934,
                lanes: [
                    0x83a598, 0xd3869b, 0xb8bb26, 0xfabd2f, 0xfe8019, 0x8ec07c, 0xfb4934,
                    0xd79921,
                ],
            },
            ThemePreset::RosePine => Self {
                dark: true,
                code: 0xe0def4,
                background: 0x191724,
                chrome: 0x1f1d2e,
                panel: 0x26233a,
                border: 0x403d52,
                row_border: 0x2d2a42,
                text: 0xe0def4,
                muted: 0x908caa,
                quiet: 0x6e6a86,
                blue: 0x9ccfd8,
                green: 0x31748f,
                amber: 0xf6c177,
                orange: 0xebbcba,
                red: 0xeb6f92,
                selected: 0x2d2945,
                hover: 0x26233a,
                primary_text: 0x191724,
                blue_tint: 0x24313b,
                green_tint: 0x1e2c36,
                amber_tint: 0x39302a,
                red_tint: 0x3b2333,
                popover: 0x26233a,
                scrim: 0x00000073,
                popover_hover: 0x312d4a,
                popover_border: 0x403d52,
                fill_blue: 0x9ccfd8,
                fill_amber: 0xf6c177,
                fill_red: 0xeb6f92,
                lanes: [
                    0x9ccfd8, 0xc4a7e7, 0x31748f, 0xf6c177, 0xebbcba, 0xeb6f92, 0xa8d5ba,
                    0x908caa,
                ],
            },
            ThemePreset::FlexokiDark => Self {
                dark: true,
                code: 0xcecdc3,
                background: 0x100f0f,
                chrome: 0x1c1b1a,
                panel: 0x22211f,
                border: 0x343331,
                row_border: 0x282726,
                text: 0xcecdc3,
                muted: 0x878580,
                quiet: 0x575653,
                blue: 0x4385be,
                green: 0x879a39,
                amber: 0xd0a215,
                orange: 0xda702c,
                red: 0xd14d41,
                selected: 0x282726,
                hover: 0x22211f,
                primary_text: 0xfffcf0,
                blue_tint: 0x1a2835,
                green_tint: 0x242918,
                amber_tint: 0x302815,
                red_tint: 0x331d1b,
                popover: 0x1c1b1a,
                scrim: 0x0000007a,
                popover_hover: 0x282726,
                popover_border: 0x403e3c,
                fill_blue: 0x4385be,
                fill_amber: 0xd0a215,
                fill_red: 0xd14d41,
                lanes: [
                    0x4385be, 0x8b7ec8, 0x879a39, 0xd0a215, 0xda702c, 0x3aa99f, 0xd14d41,
                    0xce5d97,
                ],
            },
            ThemePreset::OneDark => Self {
                dark: true,
                code: 0xabb2bf,
                background: 0x24272d,
                chrome: 0x2b2e35,
                panel: 0x2f333a,
                border: 0x3a3e47,
                row_border: 0x31353c,
                text: 0xdcdfe4,
                muted: 0x959ba6,
                quiet: 0x6c727d,
                blue: 0x74ade8,
                green: 0x98c379,
                amber: 0xe5c07b,
                orange: 0xf0883e,
                red: 0xe06c75,
                selected: 0x2f3d52,
                hover: 0x33373f,
                primary_text: 0x1e2127,
                blue_tint: 0x2a3647,
                green_tint: 0x2c3a2e,
                amber_tint: 0x3b3427,
                red_tint: 0x3e2b2f,
                popover: 0x2e3138,
                scrim: 0x0000005c,
                popover_hover: 0x3b3f48,
                popover_border: 0x434852,
                fill_blue: 0x74ade8,
                fill_amber: 0xe5c07b,
                fill_red: 0xe06c75,
                lanes: [
                    0x74ade8, 0xc678dd, 0x98c379, 0xe5c07b, 0xe06c75, 0x56b6c2, 0xd19a66,
                    0xa0a8f0,
                ],
            },
            ThemePreset::Midnight => Self {
                dark: true,
                code: 0xd9e2f2,
                background: 0x1c1c1c,
                chrome: 0x151515,
                panel: 0x252525,
                border: 0x383838,
                row_border: 0x303030,
                text: 0xe5e5e5,
                muted: 0xa1a1a1,
                quiet: 0x737373,
                blue: 0x8ab4f8,
                green: 0x86efac,
                amber: 0xfacc15,
                orange: 0xfbbf24,
                red: 0xf87171,
                selected: 0x2d2d2d,
                hover: 0x292929,
                primary_text: 0x171717,
                blue_tint: 0x243044,
                green_tint: 0x203527,
                amber_tint: 0x3a3219,
                red_tint: 0x3b2424,
                popover: 0x252525,
                scrim: 0x00000073,
                popover_hover: 0x303030,
                popover_border: 0x454545,
                fill_blue: 0x8ab4f8,
                fill_amber: 0xfacc15,
                fill_red: 0xf87171,
                lanes: [
                    0x8ab4f8, 0xc4b5fd, 0x86efac, 0xfbbf24, 0xf9a8d4, 0x67e8f9, 0xfca5a5,
                    0xa5b4fc,
                ],
            },
        }
    }

    pub fn light(preset: LightThemePreset) -> Self {
        match preset {
            LightThemePreset::CrispLight => Self {
                dark: false,
                code: 0x383a42,
                background: 0xfcfcfc,
                chrome: 0xf3f3f4,
                panel: 0xf6f6f7,
                border: 0xe0e0e3,
                row_border: 0xededef,
                text: 0x2c2d31,
                muted: 0x76787f,
                quiet: 0xa2a4aa,
                blue: 0x2f6fde,
                green: 0x3b7d3e,
                amber: 0xa86a00,
                orange: 0xd9620f,
                red: 0xc2414b,
                selected: 0xe2e8f1,
                hover: 0xebebed,
                primary_text: 0xffffff,
                blue_tint: 0xe7effc,
                green_tint: 0xe8f3e9,
                amber_tint: 0xfbf3e3,
                red_tint: 0xfbe9ea,
                popover: 0xf5f5f6,
                scrim: 0x0000001f,
                popover_hover: 0xe5e5e8,
                popover_border: 0xd8d8dc,
                fill_blue: 0x7fa9ef,
                fill_amber: 0xf0c36a,
                fill_red: 0xec8a91,
                lanes: [
                    0x2f6fde, 0x8a3fc7, 0x3b8a3e, 0xb07800, 0xc2414b, 0x1f8a99, 0xc0601a,
                    0x5b62c9,
                ],
            },
            LightThemePreset::Paper => Self {
                dark: false,
                code: 0x2b302d,
                background: 0xf0eee8,
                chrome: 0xe6e3dc,
                panel: 0xebe8e1,
                border: 0xd4d0c7,
                row_border: 0xe0ddd4,
                text: 0x1e2422,
                muted: 0x646b67,
                quiet: 0x919793,
                blue: 0x295248,
                green: 0x386b4a,
                amber: 0x946b24,
                orange: 0xb55e2d,
                red: 0xad3e3e,
                selected: 0xdcd9d0,
                hover: 0xe3e0d8,
                primary_text: 0xf5f3ee,
                blue_tint: 0xdce6e2,
                green_tint: 0xdfe9e1,
                amber_tint: 0xf0e8d5,
                red_tint: 0xf0dfdf,
                popover: 0xece9e2,
                scrim: 0x00000024,
                popover_hover: 0xe0ddd4,
                popover_border: 0xcbc7bd,
                fill_blue: 0x5c8a7c,
                fill_amber: 0xd6b16b,
                fill_red: 0xd98080,
                lanes: [
                    0x295248, 0x45697a, 0x386b4a, 0x946b24, 0xb55e2d, 0x6b567a, 0xad3e3e,
                    0x5c6e3b,
                ],
            },
            LightThemePreset::CatppuccinLatte => Self {
                dark: false,
                code: 0x4c4f69,
                background: 0xeff1f5,
                chrome: 0xe6e9ef,
                panel: 0xe9ecf2,
                border: 0xccd0da,
                row_border: 0xdce0e8,
                text: 0x4c4f69,
                muted: 0x6c6f85,
                quiet: 0x8c8fa1,
                blue: 0x1e66f5,
                green: 0x40a02b,
                amber: 0xdf8e1d,
                orange: 0xfe640b,
                red: 0xd20f39,
                selected: 0xdce2f0,
                hover: 0xe2e6ee,
                primary_text: 0xffffff,
                blue_tint: 0xdde7fb,
                green_tint: 0xdfefe0,
                amber_tint: 0xf8eedb,
                red_tint: 0xf8dfe5,
                popover: 0xeceff4,
                scrim: 0x00000021,
                popover_hover: 0xdce0e8,
                popover_border: 0xbcc0cc,
                fill_blue: 0x729ff7,
                fill_amber: 0xebb96c,
                fill_red: 0xe6728b,
                lanes: [
                    0x1e66f5, 0x8839ef, 0x40a02b, 0xdf8e1d, 0xd20f39, 0x179299, 0xfe640b,
                    0x7287fd,
                ],
            },
            LightThemePreset::GruvboxLight => Self {
                dark: false,
                code: 0x3c3836,
                background: 0xfbf1c7,
                chrome: 0xf2e5bc,
                panel: 0xf5eac2,
                border: 0xd5c4a1,
                row_border: 0xebdbb2,
                text: 0x3c3836,
                muted: 0x665c54,
                quiet: 0x928374,
                blue: 0x076678,
                green: 0x79740e,
                amber: 0xb57614,
                orange: 0xaf3a03,
                red: 0x9d0006,
                selected: 0xebdbb2,
                hover: 0xf0e2b8,
                primary_text: 0xfbf1c7,
                blue_tint: 0xdee8d6,
                green_tint: 0xece8c1,
                amber_tint: 0xf5e3b5,
                red_tint: 0xf3d4be,
                popover: 0xf4e8be,
                scrim: 0x00000026,
                popover_hover: 0xebdbb2,
                popover_border: 0xc9b896,
                fill_blue: 0x458588,
                fill_amber: 0xd79921,
                fill_red: 0xcc241d,
                lanes: [
                    0x076678, 0x8f3f71, 0x79740e, 0xb57614, 0xaf3a03, 0x427b58, 0x9d0006,
                    0x458588,
                ],
            },
            LightThemePreset::TokyoNightDay => Self {
                dark: false,
                code: 0x3760bf,
                background: 0xe6e7ed,
                chrome: 0xd8d9e0,
                panel: 0xdfe0e7,
                border: 0xc4c6d0,
                row_border: 0xd2d4dc,
                text: 0x343b58,
                muted: 0x6172b0,
                quiet: 0x848cb5,
                blue: 0x2e7de9,
                green: 0x587539,
                amber: 0x8c6c3e,
                orange: 0xb15c00,
                red: 0xd20065,
                selected: 0xcfd6e8,
                hover: 0xdadce5,
                primary_text: 0xffffff,
                blue_tint: 0xd4e1f5,
                green_tint: 0xdbe3d7,
                amber_tint: 0xe8e0d4,
                red_tint: 0xf0d5e1,
                popover: 0xe2e3ea,
                scrim: 0x00000024,
                popover_hover: 0xd4d6e0,
                popover_border: 0xb8bbc8,
                fill_blue: 0x6b9ef0,
                fill_amber: 0xb89662,
                fill_red: 0xe36298,
                lanes: [
                    0x2e7de9, 0x7847bd, 0x587539, 0x8c6c3e, 0xd20065, 0x007197, 0xb15c00,
                    0x387068,
                ],
            },
            LightThemePreset::RosePineDawn => Self {
                dark: false,
                code: 0x575279,
                background: 0xfaf4ed,
                chrome: 0xf2e9e1,
                panel: 0xf6efe8,
                border: 0xdfdad9,
                row_border: 0xede4dc,
                text: 0x575279,
                muted: 0x797593,
                quiet: 0x9893a5,
                blue: 0x286983,
                green: 0x56949f,
                amber: 0xea9d34,
                orange: 0xd7827e,
                red: 0xb4637a,
                selected: 0xece3dd,
                hover: 0xf1e8e0,
                primary_text: 0xfaf4ed,
                blue_tint: 0xe3ecee,
                green_tint: 0xe5eff0,
                amber_tint: 0xf8ecd9,
                red_tint: 0xf4e3e8,
                popover: 0xf4ece4,
                scrim: 0x00000020,
                popover_hover: 0xebe1d8,
                popover_border: 0xd6cfc9,
                fill_blue: 0x56949f,
                fill_amber: 0xefb768,
                fill_red: 0xd0899d,
                lanes: [
                    0x286983, 0x907aa9, 0x56949f, 0xea9d34, 0xd7827e, 0xb4637a, 0x6b8e78,
                    0x797593,
                ],
            },
            LightThemePreset::FlexokiLight => Self {
                dark: false,
                code: 0x100f0f,
                background: 0xfffcf0,
                chrome: 0xf2f0e5,
                panel: 0xf7f5eb,
                border: 0xdad8ce,
                row_border: 0xe6e4d9,
                text: 0x100f0f,
                muted: 0x6f6e69,
                quiet: 0x9f9d96,
                blue: 0x205ea6,
                green: 0x66800b,
                amber: 0xad8301,
                orange: 0xbc5215,
                red: 0xaf3029,
                selected: 0xe8e5d8,
                hover: 0xf0eee2,
                primary_text: 0xfffcf0,
                blue_tint: 0xe4edf5,
                green_tint: 0xecf0dc,
                amber_tint: 0xf7efd6,
                red_tint: 0xf6e4e2,
                popover: 0xf8f6ec,
                scrim: 0x00000020,
                popover_hover: 0xebe8dc,
                popover_border: 0xcecdc3,
                fill_blue: 0x4385be,
                fill_amber: 0xd0a215,
                fill_red: 0xd14d41,
                lanes: [
                    0x205ea6, 0x5e409d, 0x66800b, 0xad8301, 0xbc5215, 0x24837b, 0xaf3029,
                    0xa02f6f,
                ],
            },
            LightThemePreset::OneLight => Self {
                dark: false,
                code: 0x383a42,
                background: 0xfafafa,
                chrome: 0xeaeaeb,
                panel: 0xf0f0f1,
                border: 0xd8d8dc,
                row_border: 0xe5e5e8,
                text: 0x383a42,
                muted: 0x696c77,
                quiet: 0xa0a1a7,
                blue: 0x4078f2,
                green: 0x50a14f,
                amber: 0xc18401,
                orange: 0xd19a66,
                red: 0xe45649,
                selected: 0xdbe5f8,
                hover: 0xe6e6e8,
                primary_text: 0xffffff,
                blue_tint: 0xe5eeff,
                green_tint: 0xe6f4e6,
                amber_tint: 0xfaf0dc,
                red_tint: 0xfce7e5,
                popover: 0xf3f3f4,
                scrim: 0x0000001f,
                popover_hover: 0xe4e4e7,
                popover_border: 0xd2d2d6,
                fill_blue: 0x7aa2f7,
                fill_amber: 0xe2b14a,
                fill_red: 0xee857c,
                lanes: [
                    0x4078f2, 0xa626a4, 0x50a14f, 0xc18401, 0xe45649, 0x0184bc, 0x986801,
                    0x5c6bc0,
                ],
            },
        }
    }

    fn new(dark: bool, dark_preset: ThemePreset, light_preset: LightThemePreset) -> Self {
        if dark {
            Self::dark(dark_preset)
        } else {
            Self::light(light_preset)
        }
    }
    pub fn lane(&self, i: usize) -> u32 {
        self.lanes[i % self.lanes.len()]
    }
}

pub fn palette(cx: &App) -> Palette {
    *cx.global::<Palette>()
}
pub fn ui_font() -> SharedString {
    TYPOGRAPHY.with_borrow(|t| t.0.clone())
}
pub fn mono() -> SharedString {
    TYPOGRAPHY.with_borrow(|t| t.1.clone())
}
pub fn ui_size() -> f32 {
    TYPOGRAPHY.with_borrow(|t| t.2)
}
pub fn mono_size() -> f32 {
    TYPOGRAPHY.with_borrow(|t| t.3)
}
/// Scale a deliberately smaller or larger interface label with the selected base size.
pub fn scaled_ui(size: f32) -> f32 {
    size * ui_size() / UI_SIZE
}
/// Scale code and chip labels with the selected monospace base size.
pub fn scaled_mono(size: f32) -> f32 {
    size * mono_size() / MONO_SIZE
}

/// Switch fonts and their base sizes; `None` means the default. Every window redraws with them.
pub fn set_fonts(ui: Option<&str>, mono: Option<&str>, ui_size: Option<f32>, mono_size: Option<f32>, cx: &mut App) {
    let (def_ui, def_mono) = default_fonts(cx);
    let (ui, mono) = (SharedString::from(ui.unwrap_or(def_ui).to_string()), SharedString::from(mono.unwrap_or(def_mono).to_string()));
    TYPOGRAPHY.with_borrow_mut(|t| *t = (ui, mono, ui_size.unwrap_or(UI_SIZE), mono_size.unwrap_or(MONO_SIZE)));
    let t = Theme::global_mut(cx);
    t.font_family = ui_font();
    t.mono_font_family = self::mono();
    // Component chrome is based on a 15px rem while workspace copy is 13px.
    t.font_size = px(self::ui_size() + 2.);
    t.mono_font_size = px(self::mono_size());
    cx.refresh_windows();
}

/// Read the actual window appearance on startup and whenever macOS changes it.
pub fn sync(window: &mut Window, cx: &mut App) {
    apply(window.appearance(), cx);
    window.refresh();
}

pub fn init(cx: &mut App) {
    let (def_ui, def_mono) = default_fonts(cx);
    TYPOGRAPHY.with_borrow_mut(|t| *t = (def_ui.into(), def_mono.into(), UI_SIZE, MONO_SIZE));
    cx.set_global(ThemeConfig::default());
    apply(cx.window_appearance(), cx);
}

/// Update the active appearance mode and light/dark presets and redraw every window.
pub fn set_theme(
    mode: AppearanceMode,
    dark_preset: ThemePreset,
    light_preset: LightThemePreset,
    window: &Window,
    cx: &mut App,
) {
    cx.set_global(ThemeConfig {
        mode,
        dark_preset,
        light_preset,
    });
    apply(window.appearance(), cx);
    cx.refresh_windows();
}

fn resolve_appearance(system: WindowAppearance, mode: AppearanceMode) -> WindowAppearance {
    // `CHAT_THEME=dark` or `light` pins the appearance, for checking the other one.
    match std::env::var("CHAT_THEME").as_deref() {
        Ok("dark") => WindowAppearance::Dark,
        Ok("light") => WindowAppearance::Light,
        _ => match mode {
            AppearanceMode::System => system,
            AppearanceMode::Light => WindowAppearance::Light,
            AppearanceMode::Dark => WindowAppearance::Dark,
        },
    }
}

fn apply(system_appearance: WindowAppearance, cx: &mut App) {
    let config = *cx.global::<ThemeConfig>();
    let appearance = resolve_appearance(system_appearance, config.mode);
    Theme::change(appearance, None, cx);
    let p = Palette::new(
        ThemeMode::from(appearance).is_dark(),
        config.dark_preset,
        config.light_preset,
    );
    cx.set_global(p);
    let c = |v: u32| -> Hsla { rgb(v).into() };
    let t = Theme::global_mut(cx);
    // GPUI Component sizes controls in rem, and Root sets rem to this value.
    t.font_size = px(ui_size() + 2.);
    t.font_family = ui_font();
    t.mono_font_family = mono();
    t.mono_font_size = px(mono_size());
    t.radius = px(8.);
    t.radius_lg = px(12.);
    t.shadow = false;
    t.background = c(p.background);
    t.foreground = c(p.text);
    t.border = c(p.border);
    t.input = c(p.border);
    t.muted = c(p.chrome);
    t.muted_foreground = c(p.muted);
    t.primary = c(p.blue);
    t.primary_foreground = c(p.primary_text);
    t.primary_hover = c(p.blue).opacity(0.9);
    t.primary_active = c(p.blue).opacity(0.8);
    t.secondary = c(p.panel);
    t.secondary_foreground = c(p.text);
    t.secondary_hover = c(p.hover);
    t.secondary_active = c(p.border);
    t.accent = c(p.hover);
    t.accent_foreground = c(p.text);
    t.selection = c(p.selected);
    t.caret = c(p.blue);
    t.popover = c(p.popover);
    t.popover_foreground = c(p.text);
    t.ring = c(p.blue);
    t.link = c(p.blue);
    t.title_bar = c(p.chrome);
    t.title_bar_border = c(p.border);
    t.list_active = c(p.selected);
    t.list_active_border = c(p.selected);
    t.list_hover = c(p.hover);
    t.scrollbar = c(p.background).opacity(0.);
    t.scrollbar_thumb = c(p.quiet).opacity(if p.dark { 0.38 } else { 0.34 });
    t.scrollbar_thumb_hover = c(p.muted).opacity(if p.dark { 0.68 } else { 0.62 });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn dark_presets_have_distinct_shells() {
        let dracula = Palette::dark(ThemePreset::DraculaSoft);
        let ink = Palette::dark(ThemePreset::Ink);
        let mocha = Palette::dark(ThemePreset::CatppuccinMocha);
        let tokyo = Palette::dark(ThemePreset::TokyoNight);
        let gruvbox = Palette::dark(ThemePreset::GruvboxDark);
        let rose = Palette::dark(ThemePreset::RosePine);
        let flexoki = Palette::dark(ThemePreset::FlexokiDark);
        let one_dark = Palette::dark(ThemePreset::OneDark);
        let midnight = Palette::dark(ThemePreset::Midnight);

        assert_eq!(dracula.background, 0x282a36);
        assert_eq!(ink.background, 0x1b201e);
        assert_eq!(mocha.background, 0x1e1e2e);
        assert_eq!(tokyo.background, 0x1a1b26);
        assert_eq!(gruvbox.background, 0x282828);
        assert_eq!(rose.background, 0x191724);
        assert_eq!(flexoki.background, 0x100f0f);
        assert_eq!(one_dark.background, 0x24272d);
        assert_eq!(midnight.background, 0x1c1c1c);
        assert_ne!(dracula.blue, one_dark.blue);
    }

    #[::core::prelude::v1::test]
    fn light_presets_have_distinct_shells() {
        let crisp = Palette::light(LightThemePreset::CrispLight);
        let paper = Palette::light(LightThemePreset::Paper);
        let latte = Palette::light(LightThemePreset::CatppuccinLatte);
        let gruvbox = Palette::light(LightThemePreset::GruvboxLight);
        let tokyo = Palette::light(LightThemePreset::TokyoNightDay);
        let dawn = Palette::light(LightThemePreset::RosePineDawn);
        let flexoki = Palette::light(LightThemePreset::FlexokiLight);
        let one = Palette::light(LightThemePreset::OneLight);

        assert!(!crisp.dark);
        assert_eq!(crisp.background, 0xfcfcfc);
        assert_eq!(paper.background, 0xf0eee8);
        assert_eq!(latte.background, 0xeff1f5);
        assert_eq!(gruvbox.background, 0xfbf1c7);
        assert_eq!(tokyo.background, 0xe6e7ed);
        assert_eq!(dawn.background, 0xfaf4ed);
        assert_eq!(flexoki.background, 0xfffcf0);
        assert_eq!(one.background, 0xfafafa);
        assert_ne!(crisp.background, paper.background);
    }

    #[::core::prelude::v1::test]
    fn appearance_mode_overrides_system() {
        assert_eq!(
            resolve_appearance(WindowAppearance::Dark, AppearanceMode::Light),
            WindowAppearance::Light
        );
        assert_eq!(
            resolve_appearance(WindowAppearance::Light, AppearanceMode::Dark),
            WindowAppearance::Dark
        );
        assert_eq!(
            resolve_appearance(WindowAppearance::Dark, AppearanceMode::System),
            WindowAppearance::Dark
        );
    }
}
