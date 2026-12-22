#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ble_ota;
mod spring;
mod widgets;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ble_ota::{spawn_backend, BackendCmd, BackendEvent, ConnState, DEVICE_NAME};
use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Frame, Margin, RichText, Stroke, Vec2};
use spring::Spring;
use tokio::sync::mpsc;
use widgets::{fan_blade_icon, fluid_slider, ios_toggle, segmented_control, tactile_button, ThemePalette};

fn load_system_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".to_owned(), FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("cjk".to_owned());
            break;
        }
    }
    ctx.set_fonts(fonts);
}

struct FanGuiApp {
    cmd_tx: mpsc::UnboundedSender<BackendCmd>,
    evt_rx: mpsc::UnboundedReceiver<BackendEvent>,

    // Connection & Device state
    conn_state: ConnState,
    conn_subtitle: String,
    target_duty: u8,
    last_ble_send: Instant,
    pending_duty: Option<u8>,

    // OTA & Wi-Fi state
    ota_enabled: bool,
    wifi_mode_idx: usize, // 0 = STA, 1 = AP
    wifi_connected: bool,
    device_ip: [u8; 4],
    wifi_ssid: String,
    wifi_pass: String,
    wifi_save_nvs: bool,
    bin_path: Option<PathBuf>,
    ota_busy: bool,
    ota_progress: f32,
    ota_progress_text: String,
    last_status_poll: Instant,

    // Toast feedback
    toast: Option<(bool, String, Instant)>,

    // Apple-style springs & animation state
    dark_mode: bool,
    theme_spring: Spring,
    duty_spring: Spring,
    overshoot_spring: Spring,
    ota_toggle_spring: Spring,
    save_toggle_spring: Spring,
    mode_seg_spring: Spring,
    ota_progress_spring: Spring,
    fan_angle: f32,
    last_frame: Instant,
}

impl FanGuiApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        load_system_fonts(&cc.egui_ctx);
        let (cmd_tx, evt_rx) = spawn_backend(cc.egui_ctx.clone());

        // Auto-connect on launch for immediate responsiveness
        let _ = cmd_tx.send(BackendCmd::Connect);

        let now = Instant::now();
        Self {
            cmd_tx,
            evt_rx,
            conn_state: ConnState::Scanning,
            conn_subtitle: format!("正在扫描 {DEVICE_NAME}…"),
            target_duty: 0,
            last_ble_send: now,
            pending_duty: None,
            ota_enabled: false,
            wifi_mode_idx: 0,
            wifi_connected: false,
            device_ip: [0, 0, 0, 0],
            wifi_ssid: String::new(),
            wifi_pass: String::new(),
            wifi_save_nvs: true,
            bin_path: None,
            ota_busy: false,
            ota_progress: 0.0,
            ota_progress_text: String::new(),
            last_status_poll: now,
            toast: None,
            dark_mode: true,
            theme_spring: Spring::new(0.0, 1.0, 0.35), // 0.0 = dark, 1.0 = light
            duty_spring: Spring::new(0.0, 1.0, 0.28),
            overshoot_spring: Spring::new(0.0, 0.82, 0.30),
            ota_toggle_spring: Spring::new(0.0, 1.0, 0.22),
            save_toggle_spring: Spring::new(1.0, 1.0, 0.22),
            mode_seg_spring: Spring::new(0.0, 1.0, 0.28),
            ota_progress_spring: Spring::new(0.0, 1.0, 0.25),
            fan_angle: 0.0,
            last_frame: now,
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.evt_rx.try_recv() {
            match ev {
                BackendEvent::ConnState(st, msg) => {
                    self.conn_state = st;
                    self.conn_subtitle = msg;
                }
                BackendEvent::Duty(d) => {
                    self.target_duty = d;
                    self.duty_spring.set_target(d as f32);
                }
                BackendEvent::OtaStatus {
                    enabled,
                    mode_ap,
                    wifi_connected,
                    ip,
                } => {
                    self.ota_enabled = enabled;
                    self.wifi_mode_idx = if mode_ap { 1 } else { 0 };
                    self.wifi_connected = wifi_connected;
                    self.device_ip = ip;
                }
                BackendEvent::OtaProgress { fraction, text } => {
                    self.ota_progress = fraction;
                    self.ota_progress_spring.set_target(fraction);
                    self.ota_progress_text = text;
                }
                BackendEvent::OtaFinished { ok, message } => {
                    self.ota_busy = false;
                    if ok {
                        self.ota_progress = 1.0;
                        self.ota_progress_spring.set_target(1.0);
                    }
                    self.toast = Some((!ok, message, Instant::now()));
                }
                BackendEvent::Toast { is_error, message } => {
                    self.toast = Some((is_error, message, Instant::now()));
                }
            }
        }
    }

    fn ip_string(&self) -> String {
        if self.wifi_mode_idx == 1 && self.ota_enabled {
            "192.168.4.1".to_string()
        } else {
            format!(
                "{}.{}.{}.{}",
                self.device_ip[0], self.device_ip[1], self.device_ip[2], self.device_ip[3]
            )
        }
    }
}

impl eframe::App for FanGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();

        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.05);
        self.last_frame = now;

        // Throttle BLE duty writes during continuous drag (50ms) for zero UI lag
        if let Some(d) = self.pending_duty {
            if now.duration_since(self.last_ble_send) >= Duration::from_millis(50) {
                let _ = self.cmd_tx.send(BackendCmd::SetDuty(d));
                self.last_ble_send = now;
                self.pending_duty = None;
            }
        }

        // Poll OTA status every 1.5s while connected & OTA enabled
        if self.conn_state == ConnState::Connected
            && self.ota_enabled
            && now.duration_since(self.last_status_poll) >= Duration::from_millis(1500)
        {
            let _ = self.cmd_tx.send(BackendCmd::PollStatus);
            self.last_status_poll = now;
        }

        // Advance all Apple physics springs
        self.theme_spring.set_target(if self.dark_mode { 0.0 } else { 1.0 });
        let mut animating = false;
        animating |= self.theme_spring.step(dt);
        animating |= self.duty_spring.step(dt);
        animating |= self.overshoot_spring.step(dt);
        animating |= self.ota_toggle_spring.step(dt);
        animating |= self.save_toggle_spring.step(dt);
        animating |= self.mode_seg_spring.step(dt);
        animating |= self.ota_progress_spring.step(dt);

        // Rotate fan blades smoothly based on current duty
        let rpm_speed = (self.duty_spring.value / 100.0).clamp(0.0, 1.0);
        if rpm_speed > 0.01 {
            self.fan_angle += dt * (1.2 + rpm_speed * 14.0);
            animating = true;
        }

        let palette = ThemePalette::lerp(
            ThemePalette::dark(),
            ThemePalette::light(),
            self.theme_spring.value,
        );

        let mut visuals = if self.dark_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = palette.bg;
        visuals.override_text_color = Some(palette.text);
        visuals.widgets.inactive.bg_fill = palette.inset;
        visuals.widgets.inactive.corner_radius = CornerRadius::same(10);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(10);
        visuals.widgets.active.corner_radius = CornerRadius::same(10);
        ctx.set_visuals(visuals);

        let connected = self.conn_state == ConnState::Connected;

        egui::CentralPanel::default()
            .frame(Frame::new().fill(palette.bg).inner_margin(Margin::same(20)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // --- Top Bar: Device Identity, Status Pill & Theme Switch ---
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("ESP32-C3 风扇调速器")
                                    .size(20.0)
                                    .strong()
                                    .color(palette.text),
                            );
                            ui.horizontal(|ui| {
                                let dot_col = match self.conn_state {
                                    ConnState::Connected => palette.green,
                                    ConnState::Scanning => palette.amber,
                                    ConnState::Disconnected => palette.text_secondary,
                                };
                                let (dot_r, _) =
                                    ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                                ui.painter().circle_filled(dot_r.center(), 4.0, dot_col);
                                ui.label(
                                    RichText::new(&self.conn_subtitle)
                                        .size(12.5)
                                        .color(palette.text_secondary),
                                );
                            });
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let theme_lbl = if self.dark_mode { "浅色" } else { "深色" };
                            if tactile_button(
                                ui,
                                theme_lbl,
                                palette.inset,
                                palette.text,
                                32.0,
                                52.0,
                                true,
                            )
                            .clicked()
                            {
                                self.dark_mode = !self.dark_mode;
                            }

                            ui.add_space(6.0);

                            let (btn_lbl, btn_bg) = match self.conn_state {
                                ConnState::Connected => ("断开", palette.inset),
                                ConnState::Scanning => ("扫描中…", palette.inset),
                                ConnState::Disconnected => ("连接蓝牙", palette.accent),
                            };
                            let btn_fg = if self.conn_state == ConnState::Disconnected {
                                Color32::WHITE
                            } else {
                                palette.text
                            };
                            if tactile_button(
                                ui,
                                btn_lbl,
                                btn_bg,
                                btn_fg,
                                32.0,
                                84.0,
                                self.conn_state != ConnState::Scanning,
                            )
                            .clicked()
                            {
                                if connected {
                                    let _ = self.cmd_tx.send(BackendCmd::Disconnect);
                                } else {
                                    let _ = self.cmd_tx.send(BackendCmd::Connect);
                                }
                            }
                        });
                    });

                    ui.add_space(16.0);

                    // --- Hero Card: Fan Speed Control ---
                    card_frame(&palette).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            fan_blade_icon(ui, 44.0, self.fan_angle, palette.accent, palette.card);
                            ui.add_space(10.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("PWM 风扇转速")
                                        .size(14.0)
                                        .strong()
                                        .color(palette.text),
                                );
                                ui.label(
                                    RichText::new("GPIO0 · 25 kHz · 实时调节")
                                        .size(12.0)
                                        .color(palette.text_secondary),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let display_val = self.duty_spring.value.clamp(0.0, 100.0).round() as u8;
                                ui.label(
                                    RichText::new(format!("{display_val}%"))
                                        .size(36.0)
                                        .strong()
                                        .color(palette.text),
                                );
                            });
                        });

                        ui.add_space(14.0);

                        // Fluid Control Center Slider
                        if let Some((new_duty, immediate)) = fluid_slider(
                            ui,
                            &palette,
                            &mut self.duty_spring,
                            &mut self.overshoot_spring,
                            connected,
                        ) {
                            self.target_duty = new_duty;
                            if immediate {
                                let _ = self.cmd_tx.send(BackendCmd::SetDuty(new_duty));
                                self.last_ble_send = Instant::now();
                                self.pending_duty = None;
                            } else {
                                self.pending_duty = Some(new_duty);
                            }
                        }

                        ui.add_space(12.0);

                        // 4 Quick Presets
                        let presets = [("静音 0%", 0u8), ("轻风 30%", 30), ("均衡 60%", 60), ("全速 100%", 100)];
                        ui.columns(4, |cols| {
                            for (i, (lbl, val)) in presets.iter().enumerate() {
                                let active = self.target_duty == *val;
                                let bg = if active { palette.accent } else { palette.inset };
                                let fg = if active { Color32::WHITE } else { palette.text };
                                let w = cols[i].available_width();
                                if tactile_button(&mut cols[i], lbl, bg, fg, 34.0, w, connected).clicked() {
                                    self.target_duty = *val;
                                    self.duty_spring.set_target(*val as f32);
                                    let _ = self.cmd_tx.send(BackendCmd::SetDuty(*val));
                                }
                            }
                        });
                    });

                    ui.add_space(14.0);

                    // --- Secondary Card: OTA & Wi-Fi Provisioning ---
                    card_frame(&palette).show(ui, |ui| {
                        // Header row with iOS Toggle
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Wi-Fi OTA 无线更新")
                                        .size(15.0)
                                        .strong()
                                        .color(palette.text),
                                );
                                let sub = if !self.ota_enabled {
                                    "已关闭（省电模式，仅运行蓝牙）".to_string()
                                } else if self.wifi_mode_idx == 1 {
                                    "AP 热点：ESP32C3-Fan-OTA (192.168.4.1:9000)".to_string()
                                } else if self.wifi_connected {
                                    format!("STA 已就绪：{}:9000", self.ip_string())
                                } else {
                                    "STA 正在连接路由器…".to_string()
                                };
                                ui.label(RichText::new(sub).size(12.0).color(palette.text_secondary));
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ios_toggle(
                                    ui,
                                    &palette,
                                    &mut self.ota_enabled,
                                    &mut self.ota_toggle_spring,
                                    connected,
                                ) {
                                    let _ = self.cmd_tx.send(BackendCmd::SetOtaEnable(self.ota_enabled));
                                }
                            });
                        });

                        ui.add_space(12.0);

                        // STA / AP Segmented Control
                        if segmented_control(
                            ui,
                            &palette,
                            ["STA 路由器模式", "AP 设备热点模式"],
                            &mut self.wifi_mode_idx,
                            &mut self.mode_seg_spring,
                            connected,
                        ) {
                            let _ = self.cmd_tx.send(BackendCmd::SetWifiMode(self.wifi_mode_idx as u8));
                        }

                        // Wi-Fi Provisioning (shown in STA mode)
                        if self.wifi_mode_idx == 0 {
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new("蓝牙配网凭据")
                                    .size(12.5)
                                    .strong()
                                    .color(palette.text_secondary),
                            );
                            ui.add_space(6.0);

                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.wifi_ssid)
                                        .hint_text("Wi-Fi SSID")
                                        .desired_width(ui.available_width() * 0.48)
                                        .margin(Vec2::new(10.0, 8.0)),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.wifi_pass)
                                        .password(true)
                                        .hint_text("Wi-Fi 密码")
                                        .desired_width(ui.available_width())
                                        .margin(Vec2::new(10.0, 8.0)),
                                );
                            });

                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ios_toggle(
                                    ui,
                                    &palette,
                                    &mut self.wifi_save_nvs,
                                    &mut self.save_toggle_spring,
                                    connected,
                                );
                                ui.label(
                                    RichText::new("持久化保存到 Flash (NVS)")
                                        .size(12.5)
                                        .color(palette.text_secondary),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let can_send = connected && !self.wifi_ssid.trim().is_empty();
                                    if tactile_button(
                                        ui,
                                        "发送配网",
                                        palette.accent,
                                        Color32::WHITE,
                                        32.0,
                                        92.0,
                                        can_send,
                                    )
                                    .clicked()
                                    {
                                        let _ = self.cmd_tx.send(BackendCmd::SetWifiCreds {
                                            ssid: self.wifi_ssid.trim().to_string(),
                                            pass: self.wifi_pass.clone(),
                                            save_nvs: self.wifi_save_nvs,
                                        });
                                    }
                                });
                            });
                        }

                        ui.add_space(12.0);
                        ui.separator();
                        ui.add_space(10.0);

                        // Firmware File Picker & Push
                        ui.horizontal(|ui| {
                            let file_label = self
                                .bin_path
                                .as_ref()
                                .and_then(|p| p.file_name())
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| "未选择固件 (.bin)".to_string());
                            ui.label(RichText::new(file_label).size(13.0).color(palette.text));

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let ip_ready = self.ota_enabled
                                    && (self.wifi_mode_idx == 1 || self.wifi_connected);
                                let can_push = ip_ready && self.bin_path.is_some() && !self.ota_busy;

                                if tactile_button(
                                    ui,
                                    if self.ota_busy { "更新中…" } else { "开始 OTA" },
                                    palette.green,
                                    Color32::WHITE,
                                    32.0,
                                    90.0,
                                    can_push,
                                )
                                .clicked()
                                {
                                    if let Some(path) = self.bin_path.clone() {
                                        self.ota_busy = true;
                                        self.ota_progress = 0.0;
                                        self.ota_progress_spring.snap(0.0);
                                        self.ota_progress_text = "准备推送…".into();
                                        let _ = self.cmd_tx.send(BackendCmd::PushOta {
                                            ip: self.ip_string(),
                                            bin_path: path,
                                        });
                                    }
                                }

                                ui.add_space(6.0);

                                if tactile_button(
                                    ui,
                                    "选择 .bin",
                                    palette.inset,
                                    palette.text,
                                    32.0,
                                    82.0,
                                    !self.ota_busy,
                                )
                                .clicked()
                                {
                                    if let Some(path) = rfd::FileDialog::new()
                                        .add_filter("ESP32 Firmware", &["bin"])
                                        .pick_file()
                                    {
                                        self.bin_path = Some(path);
                                    }
                                }
                            });
                        });

                        if self.ota_busy || self.ota_progress > 0.0 {
                            ui.add_space(10.0);
                            let (bar_rect, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 8.0),
                                egui::Sense::hover(),
                            );
                            ui.painter()
                                .rect_filled(bar_rect, CornerRadius::same(4), palette.inset);
                            let w = bar_rect.width() * self.ota_progress_spring.value.clamp(0.0, 1.0);
                            if w > 0.5 {
                                let fill = egui::Rect::from_min_size(
                                    bar_rect.min,
                                    Vec2::new(w, bar_rect.height()),
                                );
                                ui.painter()
                                    .rect_filled(fill, CornerRadius::same(4), palette.green);
                            }
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(&self.ota_progress_text)
                                    .size(11.5)
                                    .color(palette.text_secondary),
                            );
                        }
                    });

                    // --- Toast Feedback Pill ---
                    if let Some((is_err, msg, ts)) = &self.toast {
                        if now.duration_since(*ts) < Duration::from_secs(5) {
                            ui.add_space(12.0);
                            let accent = if *is_err { palette.red } else { palette.green };
                            Frame::new()
                                .fill(accent.gamma_multiply(0.16))
                                .stroke(Stroke::new(1.0_f32, accent.gamma_multiply(0.45)))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(14, 9))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(RichText::new(msg).size(12.5).color(palette.text));
                                });
                        }
                    }
                });
            });

        if animating || self.pending_duty.is_some() || self.ota_enabled {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}

fn card_frame(palette: &ThemePalette) -> Frame {
    Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0_f32, palette.card_border))
        .corner_radius(CornerRadius::same(18))
        .inner_margin(Margin::same(16))
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([440.0, 560.0])
            .with_min_inner_size([400.0, 500.0])
            .with_title("ESP32-C3 风扇调速器"),
        ..Default::default()
    };
    eframe::run_native(
        "ESP32-C3 风扇调速器",
        options,
        Box::new(|cc| Ok(Box::new(FanGuiApp::new(cc)))),
    )
}
