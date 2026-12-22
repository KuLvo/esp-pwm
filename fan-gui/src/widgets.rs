use std::f32::consts::TAU;

use egui::{Color32, CornerRadius, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2};

use crate::spring::{rubberband, Spring};

#[derive(Clone, Copy)]
pub struct ThemePalette {
    pub bg: Color32,
    pub card: Color32,
    pub card_border: Color32,
    pub inset: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    pub accent: Color32,
    pub green: Color32,
    pub amber: Color32,
    pub red: Color32,
    pub thumb: Color32,
}

impl ThemePalette {
    pub fn dark() -> Self {
        Self {
            bg: Color32::from_rgb(13, 15, 20),
            card: Color32::from_rgb(24, 27, 34),
            card_border: Color32::from_rgba_unmultiplied(255, 255, 255, 24),
            inset: Color32::from_rgb(38, 42, 54),
            text: Color32::from_rgb(245, 245, 247),
            text_secondary: Color32::from_rgb(152, 152, 160),
            accent: Color32::from_rgb(10, 132, 255),
            green: Color32::from_rgb(48, 209, 88),
            amber: Color32::from_rgb(255, 159, 10),
            red: Color32::from_rgb(255, 69, 58),
            thumb: Color32::from_rgb(255, 255, 255),
        }
    }

    pub fn light() -> Self {
        Self {
            bg: Color32::from_rgb(242, 242, 247),
            card: Color32::from_rgb(255, 255, 255),
            card_border: Color32::from_rgba_unmultiplied(0, 0, 0, 18),
            inset: Color32::from_rgb(229, 229, 234),
            text: Color32::from_rgb(29, 29, 31),
            text_secondary: Color32::from_rgb(110, 110, 115),
            accent: Color32::from_rgb(0, 122, 255),
            green: Color32::from_rgb(52, 199, 89),
            amber: Color32::from_rgb(255, 149, 0),
            red: Color32::from_rgb(255, 59, 48),
            thumb: Color32::from_rgb(255, 255, 255),
        }
    }

    pub fn lerp(a: Self, b: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let lc = |c1: Color32, c2: Color32| -> Color32 {
            let [r1, g1, b1, a1] = c1.to_array();
            let [r2, g2, b2, a2] = c2.to_array();
            Color32::from_rgba_unmultiplied(
                (r1 as f32 + (r2 as f32 - r1 as f32) * t).round() as u8,
                (g1 as f32 + (g2 as f32 - g1 as f32) * t).round() as u8,
                (b1 as f32 + (b2 as f32 - b1 as f32) * t).round() as u8,
                (a1 as f32 + (a2 as f32 - a1 as f32) * t).round() as u8,
            )
        };
        Self {
            bg: lc(a.bg, b.bg),
            card: lc(a.card, b.card),
            card_border: lc(a.card_border, b.card_border),
            inset: lc(a.inset, b.inset),
            text: lc(a.text, b.text),
            text_secondary: lc(a.text_secondary, b.text_secondary),
            accent: lc(a.accent, b.accent),
            green: lc(a.green, b.green),
            amber: lc(a.amber, b.amber),
            red: lc(a.red, b.red),
            thumb: lc(a.thumb, b.thumb),
        }
    }
}

/// Draw a sleek rotating 5-blade fan icon.
pub fn fan_blade_icon(ui: &mut Ui, size: f32, angle: f32, color: Color32, hub_bg: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    let center = rect.center();
    let r = size * 0.44;

    // Subtle outer ring
    painter.circle_stroke(
        center,
        r + 2.0,
        Stroke::new(1.5_f32, color.gamma_multiply(0.22)),
    );

    // 5 curved blades approximated with smooth tear-drop polygons
    for i in 0..5 {
        let base_a = angle + (i as f32) * (TAU / 5.0);
        let tip = Pos2::new(
            center.x + base_a.cos() * (r * 0.88),
            center.y + base_a.sin() * (r * 0.88),
        );
        let left_a = base_a - 0.34;
        let right_a = base_a + 0.34;
        let p_left = Pos2::new(
            center.x + left_a.cos() * (r * 0.56),
            center.y + left_a.sin() * (r * 0.56),
        );
        let p_right = Pos2::new(
            center.x + right_a.cos() * (r * 0.56),
            center.y + right_a.sin() * (r * 0.56),
        );
        let p_mid = Pos2::new(
            center.x + (base_a + 0.14).cos() * (r * 0.84),
            center.y + (base_a + 0.14).sin() * (r * 0.84),
        );
        painter.add(egui::Shape::convex_polygon(
            vec![center, p_left, tip, p_mid, p_right],
            color.gamma_multiply(0.88),
            Stroke::NONE,
        ));
    }

    // Center hub
    painter.circle_filled(center, r * 0.24, hub_bg);
    painter.circle_stroke(center, r * 0.24, Stroke::new(1.5_f32, color));
}

/// Apple Control Center–style fluid horizontal pill slider with 1:1 tracking and rubber-banding.
/// Returns `Some(new_duty)` when the user drags or taps to change duty.
pub fn fluid_slider(
    ui: &mut Ui,
    palette: &ThemePalette,
    duty_spring: &mut Spring,
    overshoot_spring: &mut Spring,
    enabled: bool,
) -> Option<(u8, bool)> {
    let desired = Vec2::new(ui.available_width(), 48.0);
    let (base_rect, response) = ui.allocate_exact_size(desired, Sense::click_and_drag());

    let mut changed: Option<(u8, bool)> = None;
    let is_interacting = enabled && (response.dragged() || response.is_pointer_button_down_on());

    if is_interacting {
        if let Some(pos) = response.interact_pointer_pos() {
            let raw = (pos.x - base_rect.left()) / base_rect.width().max(1.0);
            if raw < 0.0 {
                let rb = rubberband(raw * base_rect.width(), base_rect.width(), 0.22);
                overshoot_spring.snap(rb);
            } else if raw > 1.0 {
                let rb = rubberband((raw - 1.0) * base_rect.width(), base_rect.width(), 0.22);
                overshoot_spring.snap(rb);
            } else {
                overshoot_spring.set_target(0.0);
            }
            let clamped = raw.clamp(0.0, 1.0);
            duty_spring.snap(clamped * 100.0);
            changed = Some(((clamped * 100.0).round() as u8, false));
        }
    } else {
        overshoot_spring.set_target(0.0);
        if enabled && response.drag_stopped() {
            changed = Some((duty_spring.target.clamp(0.0, 100.0).round() as u8, true));
        }
    }

    // Apply subtle rubber-band stretch/shift at boundaries
    let ov = overshoot_spring.value;
    let rect = if ov < 0.0 {
        Rect::from_min_max(
            Pos2::new(base_rect.left() + ov * 0.45, base_rect.top()),
            Pos2::new(base_rect.right() + ov * 0.12, base_rect.bottom()),
        )
    } else if ov > 0.0 {
        Rect::from_min_max(
            Pos2::new(base_rect.left() + ov * 0.12, base_rect.top()),
            Pos2::new(base_rect.right() + ov * 0.45, base_rect.bottom()),
        )
    } else {
        base_rect
    };

    let painter = ui.painter();
    let radius = CornerRadius::same(16);

    // Track background
    painter.rect_filled(rect, radius, palette.inset);

    // Active fill
    let frac = (duty_spring.value / 100.0).clamp(0.0, 1.0);
    let fill_w = (rect.width() * frac).max(if frac > 0.005 { 18.0 } else { 0.0 });
    if fill_w > 0.5 {
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        let fill_color = if enabled {
            palette.accent
        } else {
            palette.accent.gamma_multiply(0.45)
        };
        painter.rect_filled(fill_rect, radius, fill_color);

        // Tactile vertical handle bar inside the leading edge of the fill
        if fill_w >= 26.0 {
            let bar_x = fill_rect.right() - 10.0;
            let bar_rect = Rect::from_center_size(
                Pos2::new(bar_x, rect.center().y),
                Vec2::new(4.0, 20.0),
            );
            painter.rect_filled(
                bar_rect,
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(255, 255, 255, 210),
            );
        }
    }

    // Specular subtle border
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, palette.card_border),
        StrokeKind::Inside,
    );

    changed
}

/// Apple iOS-style toggle switch driven by a spring.
pub fn ios_toggle(
    ui: &mut Ui,
    palette: &ThemePalette,
    on: &mut bool,
    spring: &mut Spring,
    enabled: bool,
) -> bool {
    let size = Vec2::new(48.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let mut toggled = false;

    if enabled && response.clicked() {
        *on = !*on;
        spring.set_target(if *on { 1.0 } else { 0.0 });
        toggled = true;
    } else {
        spring.set_target(if *on { 1.0 } else { 0.0 });
    }

    let t = spring.value.clamp(0.0, 1.0);
    let track_color = {
        let [r1, g1, b1, _] = palette.inset.to_array();
        let [r2, g2, b2, _] = palette.green.to_array();
        let base = Color32::from_rgb(
            (r1 as f32 + (r2 as f32 - r1 as f32) * t) as u8,
            (g1 as f32 + (g2 as f32 - g1 as f32) * t) as u8,
            (b1 as f32 + (b2 as f32 - b1 as f32) * t) as u8,
        );
        if enabled {
            base
        } else {
            base.gamma_multiply(0.5)
        }
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(14), track_color);

    // Instant knob stretch on pointer-down (Apple tactile feedback)
    let pressed = enabled && response.is_pointer_button_down_on();
    let knob_w = if pressed { 27.0 } else { 22.0 };
    let knob_h = 22.0;
    let margin = 3.0;
    let travel = rect.width() - margin * 2.0 - knob_w;
    let knob_x = rect.left() + margin + travel * t;
    let knob_rect = Rect::from_min_size(
        Pos2::new(knob_x, rect.top() + margin),
        Vec2::new(knob_w, knob_h),
    );
    painter.rect_filled(knob_rect, CornerRadius::same(11), palette.thumb);

    toggled
}

/// Apple segmented control with spring-animated sliding thumb.
pub fn segmented_control(
    ui: &mut Ui,
    palette: &ThemePalette,
    labels: [&str; 2],
    selected: &mut usize,
    spring: &mut Spring,
    enabled: bool,
) -> bool {
    let desired = Vec2::new(ui.available_width(), 34.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    let mut changed = false;

    if enabled && response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let idx = if pos.x < rect.center().x { 0 } else { 1 };
            if idx != *selected {
                *selected = idx;
                spring.set_target(idx as f32);
                changed = true;
            }
        }
    } else {
        spring.set_target(*selected as f32);
    }

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(10), palette.inset);

    let pad = 3.0;
    let seg_w = (rect.width() - pad * 2.0) / 2.0;
    let thumb_x = rect.left() + pad + seg_w * spring.value.clamp(0.0, 1.0);
    let thumb_rect = Rect::from_min_size(
        Pos2::new(thumb_x, rect.top() + pad),
        Vec2::new(seg_w, rect.height() - pad * 2.0),
    );
    painter.rect_filled(thumb_rect, CornerRadius::same(8), palette.card);
    painter.rect_stroke(
        thumb_rect,
        CornerRadius::same(8),
        Stroke::new(1.0_f32, palette.card_border),
        StrokeKind::Inside,
    );

    for (i, label) in labels.iter().enumerate() {
        let seg_center = Pos2::new(rect.left() + pad + seg_w * (i as f32 + 0.5), rect.center().y);
        let is_sel = *selected == i;
        let col = if is_sel {
            palette.text
        } else {
            palette.text_secondary
        };
        painter.text(
            seg_center,
            egui::Align2::CENTER_CENTER,
            *label,
            egui::FontId::proportional(13.0),
            if enabled { col } else { col.gamma_multiply(0.5) },
        );
    }

    changed
}

/// Tactile pill button with instant pointer-down press compression (`scale ~ 0.97`).
pub fn tactile_button(
    ui: &mut Ui,
    label: &str,
    bg: Color32,
    fg: Color32,
    height: f32,
    min_width: f32,
    enabled: bool,
) -> Response {
    let desired = Vec2::new(min_width, height);
    let (base_rect, response) = ui.allocate_exact_size(
        desired,
        if enabled { Sense::click() } else { Sense::hover() },
    );

    let pressed = enabled && response.is_pointer_button_down_on();
    let hovered = enabled && response.hovered();
    let shrink = if pressed { 1.5 } else { 0.0 };
    let rect = base_rect.shrink(shrink);

    let fill = if !enabled {
        bg.gamma_multiply(0.45)
    } else if pressed {
        bg.gamma_multiply(0.84)
    } else if hovered {
        bg.gamma_multiply(1.08)
    } else {
        bg
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(11), fill);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(13.5),
        if enabled { fg } else { fg.gamma_multiply(0.55) },
    );

    response
}
