// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Light, Dark, Lilac and Mint color themes.
//!
//! The palettes reproduce upstream's Qt Fusion palettes role by role; the Slint UI
//! reads them through the `Palette` global.

/// An sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// Available application color themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// Fusion's standard light palette.
    #[default]
    Light,
    /// Dark palette.
    Dark,
    /// Lilac tinted palette.
    Lilac,
    /// Mint tinted palette.
    Mint,
}

impl ThemeMode {
    /// All themes in menu order.
    pub const ALL: [Self; 4] = [Self::Light, Self::Dark, Self::Lilac, Self::Mint];

    /// Persisted value (shared with upstream settings).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::Lilac => "lilac",
            Self::Mint => "mint",
        }
    }

    /// Parse a persisted value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == value)
    }

    /// English menu label (translated by the UI in context `MainWindow`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::Lilac => "Lilac",
            Self::Mint => "Mint",
        }
    }

    /// The palette of this theme.
    #[must_use]
    pub const fn palette(self) -> Palette {
        match self {
            Self::Light => Palette {
                window: Rgb(239, 239, 239),
                window_text: Rgb(0, 0, 0),
                base: Rgb(255, 255, 255),
                alternate_base: Rgb(247, 247, 247),
                tooltip_base: Rgb(255, 255, 220),
                tooltip_text: Rgb(0, 0, 0),
                text: Rgb(0, 0, 0),
                button: Rgb(239, 239, 239),
                button_text: Rgb(0, 0, 0),
                link: Rgb(0, 0, 255),
                highlight: Rgb(48, 140, 198),
                highlighted_text: Rgb(255, 255, 255),
                disabled_text: Rgb(190, 190, 190),
            },
            Self::Dark => Palette {
                window: Rgb(53, 53, 53),
                window_text: Rgb(255, 255, 255),
                base: Rgb(35, 35, 35),
                alternate_base: Rgb(45, 45, 45),
                tooltip_base: Rgb(25, 25, 25),
                tooltip_text: Rgb(255, 255, 255),
                text: Rgb(255, 255, 255),
                button: Rgb(53, 53, 53),
                button_text: Rgb(255, 255, 255),
                link: Rgb(42, 130, 218),
                highlight: Rgb(42, 130, 218),
                highlighted_text: Rgb(0, 0, 0),
                disabled_text: Rgb(127, 127, 127),
            },
            Self::Lilac => tinted(
                Rgb(248, 244, 255),
                Rgb(255, 252, 255),
                Rgb(238, 229, 250),
                Rgb(231, 218, 246),
                Rgb(49, 37, 66),
                Rgb(151, 104, 196),
            ),
            Self::Mint => tinted(
                Rgb(239, 251, 246),
                Rgb(252, 255, 253),
                Rgb(221, 244, 235),
                Rgb(207, 236, 225),
                Rgb(28, 60, 50),
                Rgb(42, 157, 116),
            ),
        }
    }
}

/// The color roles the UI uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Window background.
    pub window: Rgb,
    /// Text on the window background.
    pub window_text: Rgb,
    /// Background of inputs and the table.
    pub base: Rgb,
    /// Alternating table rows.
    pub alternate_base: Rgb,
    /// Tooltip background.
    pub tooltip_base: Rgb,
    /// Tooltip text.
    pub tooltip_text: Rgb,
    /// Text in inputs and the table.
    pub text: Rgb,
    /// Button face.
    pub button: Rgb,
    /// Button label.
    pub button_text: Rgb,
    /// Links.
    pub link: Rgb,
    /// Selection and progress accent.
    pub highlight: Rgb,
    /// Text on the accent.
    pub highlighted_text: Rgb,
    /// Disabled text.
    pub disabled_text: Rgb,
}

const fn tinted(
    window: Rgb,
    base: Rgb,
    alternate_base: Rgb,
    button: Rgb,
    text: Rgb,
    accent: Rgb,
) -> Palette {
    Palette {
        window,
        window_text: text,
        base,
        alternate_base,
        tooltip_base: text,
        tooltip_text: base,
        text,
        button,
        button_text: text,
        link: accent,
        highlight: accent,
        highlighted_text: Rgb(255, 255, 255),
        disabled_text: Rgb(118, 126, 122),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_round_trip() {
        for mode in ThemeMode::ALL {
            assert_eq!(ThemeMode::parse(mode.as_str()), Some(mode));
            assert!(!mode.label().is_empty());
        }
        assert_eq!(ThemeMode::parse("neon"), None);
        let labels: Vec<&str> = ThemeMode::ALL.into_iter().map(ThemeMode::label).collect();
        assert_eq!(labels, ["Light", "Dark", "Lilac", "Mint"]);
        assert_eq!(ThemeMode::default(), ThemeMode::Light);
    }

    #[test]
    fn palettes_match_upstream_roles() {
        let dark = ThemeMode::Dark.palette();
        assert_eq!(dark.window, Rgb(53, 53, 53));
        assert_eq!(dark.highlight, Rgb(42, 130, 218));
        let lilac = ThemeMode::Lilac.palette();
        assert_eq!(lilac.highlight, Rgb(151, 104, 196));
        assert_eq!(lilac.tooltip_base, lilac.text);
        assert_eq!(lilac.tooltip_text, lilac.base);
        let mint = ThemeMode::Mint.palette();
        assert_eq!(mint.window, Rgb(239, 251, 246));
        assert_eq!(mint.disabled_text, Rgb(118, 126, 122));
        assert_eq!(ThemeMode::Light.palette().base, Rgb(255, 255, 255));
    }
}
