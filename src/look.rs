//! Colors, fonts and the window icon.

use std::sync::Arc;

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Theme, vec2};

pub struct Palette {
    pub page: Color32,
    pub panel: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    /// Your side of the conversation.
    pub own: Color32,
    pub own_bubble: Color32,
    /// The other side.
    pub other: Color32,
    pub other_bubble: Color32,
    pub on_accent: Color32,
    pub warning: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const LIGHT: Palette = Palette {
    page: rgb(0xF3F6F5),
    panel: rgb(0xFFFFFF),
    line: rgb(0xD5DDDA),
    text: rgb(0x16211E),
    muted: rgb(0x56645F),
    own: rgb(0x0B6B5D),
    own_bubble: rgb(0xD9EEE9),
    other: rgb(0x9C4210),
    other_bubble: rgb(0xFBE7D9),
    on_accent: rgb(0xFFFFFF),
    warning: rgb(0xA32A1E),
};

const DARK: Palette = Palette {
    page: rgb(0x131817),
    panel: rgb(0x1C2321),
    line: rgb(0x33403C),
    text: rgb(0xE7EDEA),
    muted: rgb(0x9DABA6),
    own: rgb(0x5CC9B4),
    own_bubble: rgb(0x1C3C36),
    other: rgb(0xF29B66),
    other_bubble: rgb(0x43291A),
    on_accent: rgb(0x0C1513),
    warning: rgb(0xFF9C8F),
};

pub fn palette(ui: &egui::Ui) -> &'static Palette {
    if ui.visuals().dark_mode { &DARK } else { &LIGHT }
}

pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("strong".into()))
}

pub fn apply(context: &egui::Context) {
    context.set_fonts(fonts());
    for (theme, colors) in [(Theme::Light, &LIGHT), (Theme::Dark, &DARK)] {
        context.style_mut_of(theme, |style| {
            style.text_styles.insert(TextStyle::Body, FontId::proportional(15.0));
            style.text_styles.insert(TextStyle::Button, FontId::proportional(15.0));
            style.text_styles.insert(TextStyle::Small, FontId::proportional(13.0));
            style.text_styles.insert(TextStyle::Monospace, FontId::monospace(13.5));
            style.spacing.item_spacing = vec2(8.0, 8.0);
            style.spacing.button_padding = vec2(12.0, 6.0);
            style.spacing.interact_size.y = 32.0;

            let visuals = &mut style.visuals;
            visuals.override_text_color = Some(colors.text);
            visuals.weak_text_color = Some(colors.muted);
            visuals.panel_fill = colors.page;
            visuals.window_fill = colors.panel;
            visuals.window_stroke = Stroke::new(1.0, colors.line);
            visuals.extreme_bg_color = colors.panel;
            visuals.text_edit_bg_color = Some(colors.panel);
            visuals.selection.bg_fill = colors.own.gamma_multiply(0.35);
            visuals.selection.stroke = Stroke::new(2.0, colors.own);
            let widgets = &mut visuals.widgets;
            widgets.noninteractive.bg_stroke = Stroke::new(1.0, colors.line);
            for (widget, line) in [
                (&mut widgets.inactive, colors.line),
                (&mut widgets.hovered, colors.muted),
                (&mut widgets.active, colors.own),
            ] {
                widget.weak_bg_fill = colors.panel;
                widget.bg_fill = colors.panel;
                widget.bg_stroke = Stroke::new(1.0, line);
                widget.corner_radius = CornerRadius::same(6);
                widget.expansion = 0.0;
            }
        });
    }
}

/// Uses the Windows interface font when it is there, and egui's own font otherwise.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let mut strong = fonts.families[&FontFamily::Proportional].clone();
    for (name, file) in [("regular", "segoeui.ttf"), ("strong", "seguisb.ttf")] {
        let Ok(data) = std::fs::read(format!("C:/Windows/Fonts/{file}")) else { continue };
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(data)));
        if name == "regular" {
            fonts.families.entry(FontFamily::Proportional).or_default().insert(0, name.into());
        } else {
            strong.insert(0, name.into());
        }
    }
    fonts.families.insert(FontFamily::Name("strong".into()), strong);
    fonts
}

/// Two linked rings, one in each side's color.
pub fn icon() -> egui::IconData {
    const SIZE: usize = 64;
    let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let on_ring = |center: f32| {
                let distance = (x as f32 + 0.5 - center).hypot(y as f32 + 0.5 - 32.0);
                (4.5 - (distance - 15.0).abs()).clamp(0.0, 1.0)
            };
            let (left, right) = (on_ring(21.0), on_ring(43.0));
            // The left ring passes over at the top and under at the bottom.
            let left_on_top = y < SIZE / 2;
            let use_left = if left > 0.0 && right > 0.0 { left_on_top } else { left > 0.0 };
            let (color, alpha) = if use_left { (rgb(0x1FA08C), left) } else { (rgb(0xE07A3C), right) };
            rgba.extend([color.r(), color.g(), color.b(), (alpha * 255.0) as u8]);
        }
    }
    egui::IconData { rgba, width: SIZE as u32, height: SIZE as u32 }
}
