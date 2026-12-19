use crate::state::AppTheme;
use iced::widget::{button, container};
use iced::{Border, Color, Shadow, Theme, Vector};

#[derive(Copy, Clone, Debug)]
pub struct PaletteTokens {
    pub canvas_bg: Color,
    pub toolbar_bg: Color,
    pub sidebar_bg: Color,
    pub surface_bg: Color,
    pub border: Color,
    pub text_primary: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub paper_shadow: Color,
}

pub fn tokens(theme: AppTheme) -> PaletteTokens {
    match theme {
        AppTheme::Light => PaletteTokens {
            canvas_bg: Color::from_rgb8(0xEC, 0xEE, 0xF2),
            toolbar_bg: Color::from_rgb8(0xF8, 0xF9, 0xFB),
            sidebar_bg: Color::from_rgb8(0xF3, 0xF4, 0xF7),
            surface_bg: Color::from_rgb8(0xFF, 0xFF, 0xFF),
            border: Color::from_rgb8(0xD8, 0xDC, 0xE3),
            text_primary: Color::from_rgb8(0x1C, 0x1E, 0x24),
            text_muted: Color::from_rgb8(0x5E, 0x64, 0x70),
            accent: Color::from_rgb8(0x25, 0x63, 0xEB),
            accent_soft: Color::from_rgba8(0x25, 0x63, 0xEB, 0.14),
            paper_shadow: Color::from_rgba8(0x00, 0x00, 0x00, 0.16),
        },
        AppTheme::Dark => PaletteTokens {
            canvas_bg: Color::from_rgb8(0x16, 0x18, 0x1D),
            toolbar_bg: Color::from_rgb8(0x1F, 0x22, 0x29),
            sidebar_bg: Color::from_rgb8(0x1B, 0x1D, 0x24),
            surface_bg: Color::from_rgb8(0x26, 0x2A, 0x33),
            border: Color::from_rgb8(0x33, 0x38, 0x44),
            text_primary: Color::from_rgb8(0xEB, 0xEE, 0xF4),
            text_muted: Color::from_rgb8(0x96, 0x9E, 0xAF),
            accent: Color::from_rgb8(0x60, 0xA5, 0xFA),
            accent_soft: Color::from_rgba8(0x60, 0xA5, 0xFA, 0.18),
            paper_shadow: Color::from_rgba8(0x00, 0x00, 0x00, 0.45),
        },
    }
}

pub fn toolbar_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(t.toolbar_bg.into()),
        text_color: Some(t.text_primary),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn sidebar_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(t.sidebar_bg.into()),
        text_color: Some(t.text_primary),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn canvas_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(t.canvas_bg.into()),
        text_color: Some(t.text_primary),
        ..Default::default()
    }
}

pub fn paper_frame_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Color::WHITE.into()),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: 2.0.into(),
        },
        shadow: Shadow {
            color: t.paper_shadow,
            offset: Vector::new(0.0, 6.0),
            blur_radius: 18.0,
        },
        snap: true,
        ..Default::default()
    }
}

pub fn card_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(t.surface_bg.into()),
        text_color: Some(t.text_primary),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: 12.0.into(),
        },
        ..Default::default()
    }
}

pub fn ghost_button_style(t: PaletteTokens, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if active {
            t.accent_soft
        } else {
            match status {
                button::Status::Hovered => t.surface_bg,
                button::Status::Pressed => t.accent_soft,
                _ => Color::TRANSPARENT,
            }
        };
        let border_color = if active { t.accent } else { Color::TRANSPARENT };
        let text_color = if status == button::Status::Disabled {
            t.text_muted
        } else if active {
            t.accent
        } else {
            t.text_primary
        };
        button::Style {
            background: Some(bg.into()),
            text_color,
            border: Border {
                color: border_color,
                width: 1.0,
                radius: 6.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn primary_button_style(t: PaletteTokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => Color::from_rgba(t.accent.r, t.accent.g, t.accent.b, 0.88),
            button::Status::Pressed => Color::from_rgba(t.accent.r, t.accent.g, t.accent.b, 0.76),
            _ => t.accent,
        };
        button::Style {
            background: Some(bg.into()),
            text_color: Color::WHITE,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn thumb_button_style(t: PaletteTokens, selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let border_color = if selected {
            t.accent
        } else if status == button::Status::Hovered {
            t.text_muted
        } else {
            t.border
        };
        let bg = if selected {
            t.accent_soft
        } else {
            t.surface_bg
        };
        button::Style {
            background: Some(bg.into()),
            text_color: t.text_primary,
            border: Border {
                color: border_color,
                width: if selected { 2.0 } else { 1.0 },
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}
