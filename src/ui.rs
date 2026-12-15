use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle};
use crate::merge::RgbaImage;

use crate::Settings;

const PREVIEW_NAME: &str = "imageres.dll.mun";

const VARIANTS: [(&str, &str, bool); 5] = [
    ("arc", "Vanilla ARC", true),
    ("dark-grey", "ARC Dark Grey", false),
    ("arc-symbolic", "ARC Symbolic", false),
    ("neutral-brown", "ARC Neutral Brown", false),
    ("neutral-grey", "ARC Neutral Grey", false),
];

fn variant_label(id: &str) -> &'static str {
    VARIANTS
        .iter()
        .find(|v| v.0 == id)
        .map(|v| v.1)
        .unwrap_or("Vanilla ARC")
}

fn accent() -> Color32 {
    Color32::from_rgb(0x3E, 0x86, 0xC2)
}

fn panel() -> Color32 {
    Color32::from_rgb(0x2D, 0x2D, 0x30)
}

fn danger() -> Color32 {
    Color32::from_rgb(0xE5, 0x53, 0x4B)
}

fn healthy() -> Color32 {
    Color32::from_rgb(0x4C, 0xAF, 0x50)
}

fn warned() -> Color32 {
    Color32::from_rgb(0xD7, 0xA4, 0x3C)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfirmKind {
    Install,
    Apply,
    Revert,
    Repair,
    Uninstall,
    Refresh,
    Merge,
    TaskOn,
    TaskOff,
    RefreshWorker,
    #[cfg(feature = "live-installer")]
    LiveInstall,
}

impl ConfirmKind {
    fn action(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Apply => "apply",
            Self::Revert => "revert",
            Self::Repair => "repair",
            Self::Uninstall => "uninstall",
            Self::Refresh => "refresh",
            Self::Merge => "merge",
            Self::TaskOn => "task-on",
            Self::TaskOff => "task-off",
            Self::RefreshWorker => "refresh-worker",
            #[cfg(feature = "live-installer")]
            Self::LiveInstall => "install",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Install => "Build install preview (sandbox)",
            Self::Apply => "Apply",
            Self::Revert => "Revert",
            Self::Repair => "Repair",
            Self::Uninstall => "Uninstall",
            Self::Refresh => "Refresh cache",
            Self::Merge => "Build merged payload (sandbox)",
            Self::TaskOn => "Build task-on preview (sandbox)",
            Self::TaskOff => "Build task-off preview (sandbox)",
            Self::RefreshWorker => "Build refresh-worker preview (sandbox)",
            #[cfg(feature = "live-installer")]
            Self::LiveInstall => "Install ARC (LIVE)",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::Install => "Produces a full install result in the isolated sandbox.",
            Self::Apply => {
                "Re-applies the built stage in the sandbox. Brightness changes take effect on Install or Merge."
            }
            Self::Revert => "Rehearses restoring the recorded originals in the sandbox.",
            Self::Repair => "Rehearses a repair against the recorded originals in the sandbox.",
            Self::Uninstall => {
                "Rehearses stock-file restoration and manifest removal in the sandbox."
            }
            Self::Refresh => "Rehearses the cache-refresh step in the sandbox.",
            Self::Merge => "Builds the merged payload under the sandbox install root only.",
            Self::TaskOn => "Rehearses task registration in the sandbox.",
            Self::TaskOff => "Rehearses task removal in the sandbox.",
            Self::RefreshWorker => "Rehearses the refresh-worker plan in the sandbox.",
            #[cfg(feature = "live-installer")]
            Self::LiveInstall => {
                "REAL install on this PC: writes the embedded Arc theme files, records the install, then refreshes the icon cache and restarts Explorer so the icons change at once. Sandbox previews change nothing."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Compare,
    Before,
    After,
}

fn universal_brightness(blue: i16, dark: i16) -> i16 {
    if dark != 0 {
        dark
    } else {
        blue
    }
}

fn project_settings(settings: &Settings) -> Settings {
    let v = universal_brightness(settings.blue, settings.dark);
    let variant = crate::canonical_variant(&settings.variant)
        .unwrap_or_else(|_| "arc".to_owned());
    Settings {
        variant,
        blue: v,
        dark: v,
    }
}

fn live_badge_text() -> String {
    match crate::install::recorded_settings(&crate::live_paths().0) {
        Some(s) => format!(
            "Live: built ({}, brightness {:+})",
            s.variant,
            universal_brightness(s.blue, s.dark)
        ),
        None => "Live: Not installed".to_owned(),
    }
}

fn confirm_scope(kind: ConfirmKind) -> &'static str {
    #[cfg(feature = "live-installer")]
    if kind == ConfirmKind::LiveInstall {
        return "LIVE install: real files on this PC will change.";
    }
    scope_text()
}

fn scope_text() -> &'static str {
    "Sandbox preview: no host files are changed."
}

fn load_base(variant: &str) -> anyhow::Result<RgbaImage> {
    let stock = crate::payload::stock_bytes(PREVIEW_NAME)?;
    let theme = crate::payload::theme_pe(variant, PREVIEW_NAME, &stock)?;
    crate::merge::preview(&theme)
}

fn set_texture(
    slot: &mut Option<TextureHandle>,
    ctx: &egui::Context,
    name: &str,
    rgba: &RgbaImage,
) {
    let (w, h) = (rgba.w as usize, rgba.h as usize);
    let image = ColorImage::from_rgba_unmultiplied([w, h], rgba.px.as_slice());
    if let Some(texture) = slot.as_mut() {
        if texture.size() == image.size {
            texture.set(image, egui::TextureOptions::LINEAR);
            return;
        }
    }
    *slot = Some(ctx.load_texture(name.to_owned(), image, egui::TextureOptions::LINEAR));
}

struct ArcInstallerApp {
    settings: Settings,
    busy: bool,
    receiver: Option<Receiver<anyhow::Result<String>>>,
    pending: Option<ConfirmKind>,
    view: View,
    show_advanced: bool,
    show_output: bool,
    status: String,
    last_action: Option<String>,
    last_output: String,
    last_error: Option<String>,
    base: Option<(String, RgbaImage)>,
    before_texture: Option<TextureHandle>,
    after_texture: Option<TextureHandle>,
    preview_key: Option<(String, i16, i16)>,
    preview_error: Option<String>,
    live_badge: String,
    last_was_live: bool,
}

impl ArcInstallerApp {
    fn new(cc: &eframe::CreationContext<'_>, settings: Settings) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let mut style = (*cc.egui_ctx.style()).clone();
        style.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(17.0));
        style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(12.5));
        style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(12.5));
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        cc.egui_ctx.set_style(style);
        let settings = project_settings(&settings);
        Self {
            settings,
            busy: false,
            receiver: None,
            pending: None,
            view: View::Compare,
            show_advanced: false,
            show_output: false,
            status: "Ready".to_owned(),
            last_action: None,
            last_output: String::new(),
            last_error: None,
            base: None,
            before_texture: None,
            after_texture: None,
            preview_key: None,
            preview_error: None,
            live_badge: live_badge_text(),
            last_was_live: false,
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let outcome = if let Some(rx) = self.receiver.as_ref() {
            Some(rx.try_recv())
        } else {
            None
        };
        let Some(outcome) = outcome else {
            return;
        };
        match outcome {
            Ok(Ok(output)) => {
                self.last_output = output;
                self.last_error = None;
                self.status = format!("{} completed", self.last_action.as_deref().unwrap_or("Action"));
                self.show_output = true;
                if self.last_was_live {
                    self.live_badge = live_badge_text();
                }
                self.last_was_live = false;
                self.busy = false;
                self.receiver = None;
                ctx.request_repaint();
            }
            Ok(Err(err)) => {
                let text = format!("{err:#}");
                self.last_output = text.clone();
                self.last_error = Some(text);
                self.status = format!("{} failed", self.last_action.as_deref().unwrap_or("Action"));
                self.show_output = true;
                self.last_was_live = false;
                self.busy = false;
                self.receiver = None;
                ctx.request_repaint();
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.last_error = Some("action worker stopped unexpectedly".to_owned());
                self.status = "Action worker failed".to_owned();
                self.show_output = true;
                self.last_was_live = false;
                self.busy = false;
                self.receiver = None;
                ctx.request_repaint();
            }
        }
    }

    fn spawn(&mut self, ctx: &egui::Context, action: &'static str) {
        if self.busy {
            return;
        }
        let settings = self.settings.clone();
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        self.receiver = Some(rx);
        self.busy = true;
        self.last_action = Some(action.to_owned());
        self.last_error = None;
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<String> {
                let (root, system) = crate::demo_paths()?;
                crate::run(action, &settings, &root, &system, false)
            })();
            let _ = tx.send(outcome);
            wake.request_repaint();
        });
    }

    fn spawn_live_kind(&mut self, ctx: &egui::Context, action: &'static str) {
        if self.busy {
            return;
        }
        let settings = self.settings.clone();
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        self.receiver = Some(rx);
        self.busy = true;
        self.last_action = Some(action.to_owned());
        self.last_was_live = true;
        self.last_error = None;
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<String> {
                let (root, system) = crate::live_paths();
                crate::security::preflight(&system)?;
                crate::run(action, &settings, &root, &system, true)
            })();
            let _ = tx.send(outcome);
            wake.request_repaint();
        });
    }

    fn spawn_status(&mut self, ctx: &egui::Context, action: &'static str) {
        // status/verify are read-only: run them against the LIVE paths so
        // the answer reflects the real install, not a fresh sandbox copy.
        if self.busy {
            return;
        }
        let settings = self.settings.clone();
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        self.receiver = Some(rx);
        self.busy = true;
        self.last_action = Some(action.to_owned());
        // Read-only status/verify run with live=true so the report reflects
        // the real install. Without the live feature they fall back to the
        // sandbox paths, mirroring the lifecycle-button routing.
        let use_live = {
            #[cfg(feature = "live-installer")]
            {
                true
            }
            #[cfg(not(feature = "live-installer"))]
            {
                false
            }
        };
        self.last_was_live = use_live;
        self.last_error = None;
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<String> {
                if use_live {
                    let (root, system) = crate::live_paths();
                    crate::security::preflight(&system)?;
                    crate::run(action, &settings, &root, &system, true)
                } else {
                    let (root, system) = crate::demo_paths()?;
                    crate::run(action, &settings, &root, &system, false)
                }
            })();
            let _ = tx.send(outcome);
            wake.request_repaint();
        });
    }

    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let key = (
            self.settings.variant.clone(),
            self.settings.blue,
            self.settings.dark,
        );
        if self.preview_key.as_ref() == Some(&key) {
            return;
        }
        let key = key;

        if self.base.as_ref().map(|b| b.0.as_str()) != Some(self.settings.variant.as_str()) {
            self.base = None;
            self.before_texture = None;
            self.after_texture = None;
            match load_base(&self.settings.variant) {
                Ok(rgba) => {
                    self.base = Some((self.settings.variant.clone(), rgba));
                    self.preview_error = None;
                }
                Err(err) => self.preview_error = Some(format!("{err:#}")),
            }
        }

        if let Some((_, rgba)) = &self.base {
            let mut adjusted = rgba.clone();
            crate::color::adjust_sized(
                &mut adjusted.px,
                adjusted.w as usize,
                adjusted.h as usize,
                &self.settings,
            );
            set_texture(&mut self.before_texture, ctx, "arc-before", rgba);
            set_texture(&mut self.after_texture, ctx, "arc-after", &adjusted);
            // Commit the key only after a successful load+texture set, so a
            // transient failure retries instead of poisoning the preview.
            self.preview_key = Some(key);
        }
    }

    fn confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(kind) = self.pending else {
            return;
        };
        let summary = format!(
            "Variant: {} ({}) | Brightness {:+} (blue {:+}, dark {:+})",
            self.settings.variant,
            variant_label(&self.settings.variant),
            self.settings.dark,
            self.settings.blue,
            self.settings.dark
        );
        let recorded = crate::install::recorded_settings(&crate::live_paths().0);
        #[cfg(feature = "live-installer")]
        let live_now = kind == ConfirmKind::LiveInstall
            || (recorded.is_some()
                && matches!(
                    kind,
                    ConfirmKind::Apply
                        | ConfirmKind::Revert
                        | ConfirmKind::Repair
                        | ConfirmKind::Uninstall
                        | ConfirmKind::Refresh
                ));
        #[cfg(not(feature = "live-installer"))]
        let live_now = false;
        let mut cancel = false;
        let mut confirm = false;
        let response = egui::Modal::new(egui::Id::new("arc-installer-confirm")).show(ctx, |ui| {
            ui.heading(kind.title());
            ui.label(kind.detail());
            ui.add_space(4.0);
            if live_now {
                ui.colored_label(danger(), "LIVE: this acts on the real install on this PC.");
            } else {
                ui.colored_label(accent(), scope_text());
            }
            ui.label(RichText::new(summary).weak());
            if recorded.is_some() {
                ui.label(
                    RichText::new("Recorded live install present: lifecycle actions act LIVE.")
                        .weak(),
                );
            }
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
                let label = if live_now {
                    format!("Confirm LIVE {}", kind.action())
                } else {
                    format!("Confirm {}", kind.action())
                };
                let button = egui::Button::new(RichText::new(label).strong());
                if ui.add(button).clicked() {
                    confirm = true;
                }
            });
        });
        if cancel || response.should_close() {
            self.pending = None;
        } else if confirm {
            self.pending = None;
            #[cfg(feature = "live-installer")]
            {
                if kind == ConfirmKind::LiveInstall {
                    self.spawn_live_kind(ctx, "install");
                } else if recorded.is_some()
                    && matches!(
                        kind,
                        ConfirmKind::Apply
                            | ConfirmKind::Revert
                            | ConfirmKind::Repair
                            | ConfirmKind::Uninstall
                            | ConfirmKind::Refresh
                    )
                {
                    self.spawn_live_kind(ctx, kind.action());
                } else {
                    self.spawn(ctx, kind.action());
                }
            }
            #[cfg(not(feature = "live-installer"))]
            self.spawn(ctx, kind.action());
        }
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("ArcInstaller").size(17.0).strong());
            ui.label(RichText::new(&self.live_badge).weak());
        });
        self.draw_status(ui);
        ui.separator();
        ui.columns(2, |cols| {
            cols[0].set_max_width(310.0);
            egui::ScrollArea::vertical()
                .id_salt("left")
                .show(&mut cols[0], |ui| {
                    self.draw_theme(ui);
                    ui.separator();
                    self.draw_actions(ui);
                });
            self.refresh_preview(cols[1].ctx());
            self.draw_preview(&mut cols[1]);
        });
        ui.separator();
        self.draw_output(ui);
    }

    fn draw_status(&mut self, ui: &mut egui::Ui) {
        egui::Frame::new()
            .fill(panel())
            .inner_margin(8.0)
            .corner_radius(6.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let color = if self.busy {
                        warned()
                    } else if self.last_error.is_some() {
                        danger()
                    } else {
                        healthy()
                    };
                    ui.label(RichText::new("\u{25CF}").color(color).size(11.0));
                    ui.strong(self.status.as_str());
                });
                ui.horizontal_wrapped(|ui| {
                    ui.add_enabled_ui(!self.busy, |ui| {
                        if ui.button("Check status").clicked() {
                            self.spawn_status(ui.ctx(), "status");
                        }
                        if ui.button("Verify").clicked() {
                            self.spawn_status(ui.ctx(), "verify");
                        }
                    });
                    if self.busy {
                        ui.label(RichText::new("working...").weak());
                    }
                });
                if let Some(err) = &self.last_error {
                    ui.colored_label(danger(), format!("Last error: {err}"));
                }
            });
    }

    fn draw_theme(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Theme").strong());
        for (id, label, featured) in VARIANTS {
            let selected = self.settings.variant == id;
            let text = if selected {
                format!("\u{2713} {label}")
            } else if featured {
                format!("{label} (default)")
            } else {
                label.to_owned()
            };
            if ui.selectable_value(&mut self.settings.variant, id.to_owned(), text).clicked() {
                self.status = "Ready".to_owned();
            }
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Brightness").strong());
            ui.add_enabled_ui(self.settings.dark != 0, |ui| {
                if ui.button("Reset to original").clicked() {
                    self.settings.blue = 0;
                    self.settings.dark = 0;
                    self.status = "Ready".to_owned();
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("Darker");
            let mut v = self.settings.dark;
            let r = ui.add(egui::Slider::new(&mut v, -100..=100).show_value(false));
            ui.label(format!("{:+}", v));
            ui.label("Brighter");
            if r.changed() {
                self.settings.blue = v;
                self.settings.dark = v;
                self.status = "Ready".to_owned();
            }
        });
        ui.label(
            RichText::new(format!(
                "-100 darker \u{00b7} 0 untouched {} \u{00b7} +100 brighter.",
                variant_label(&self.settings.variant)
            ))
            .weak(),
        );
        ui.label(RichText::new("Applies to blues and neutrals together.").weak());
        if let Some(rec) = crate::install::recorded_settings(&crate::live_paths().0) {
            if rec.variant != self.settings.variant
                || rec.blue != self.settings.blue
                || rec.dark != self.settings.dark
            {
                ui.label(
                    RichText::new(format!(
                        "Recorded install: {}, blue {:+}, dark {:+}. The panel uses {} at {:+} until you Install.",
                        rec.variant,
                        rec.blue,
                        rec.dark,
                        variant_label(&self.settings.variant),
                        universal_brightness(rec.blue, rec.dark)
                    ))
                    .weak(),
                );
            }
        }
    }

    fn draw_preview(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Preview").strong());
            ui.label(RichText::new("imageres.dll.mun - after recolor").weak());
        });
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.view, View::Compare, "Compare");
            ui.selectable_value(&mut self.view, View::Before, "Before");
            ui.selectable_value(&mut self.view, View::After, "After");
        });
        if let Some(err) = &self.preview_error {
            ui.colored_label(danger(), format!("Preview unavailable: {err}"));
            if ui.button("Retry").clicked() {
                self.preview_key = None;
                self.base = None;
                self.before_texture = None;
                self.after_texture = None;
            }
            return;
        }
        let columns = if self.view == View::Compare { 2.0 } else { 1.0 };
        let width = ui.available_width().min(ui.clip_rect().right() - ui.cursor().left());
        let gap = ui.spacing().item_spacing.x * (columns - 1.0);
        let max = ((width - gap - 12.0) / columns).floor().clamp(1.0, 240.0);
        ui.horizontal_top(|ui| {
            if self.view != View::After {
                self.preview_cell(ui, self.before_texture.as_ref(), "Before", max);
            }
            if self.view != View::Before {
                self.preview_cell(ui, self.after_texture.as_ref(), "After", max);
            }
        });
        if self.view == View::Compare {
            if self.settings.dark == 0 {
                ui.label(
                    RichText::new(
                        "Before and After are identical at Brightness +0 - drag the slider to see the change.",
                    )
                    .weak(),
                );
            } else {
                ui.label(
                    RichText::new(format!(
                        "After shows {} at Brightness {:+}.",
                        variant_label(&self.settings.variant),
                        self.settings.dark
                    ))
                    .weak(),
                );
            }
        }
        if self.view != View::Before {
            if let Some(tex) = &self.after_texture {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    for size in [48.0f32, 32.0, 16.0] {
                        ui.vertical(|ui| {
                            ui.add_sized(
                                [size, size],
                                egui::Image::new(tex)
                                    .max_size(egui::vec2(size, size))
                                    .maintain_aspect_ratio(true),
                            );
                            ui.label(RichText::new(format!("{}", size as i32)).weak());
                        });
                    }
                    ui.label(RichText::new("actual sizes").weak());
                });
            }
        }
    }

    fn preview_cell(
        &self,
        ui: &mut egui::Ui,
        texture: Option<&TextureHandle>,
        label: &str,
        max: f32,
    ) {
        ui.vertical(|ui| {
            ui.label(RichText::new(label).size(11.0).strong());
            egui::Frame::new()
                .fill(panel())
                .corner_radius(6.0)
                .inner_margin(6.0)
                .show(ui, |ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(max, max), egui::Sense::hover());
                    let painter = ui.painter().clone();
                    let cell = 10.0f32;
                    let mut row = 0i32;
                    let mut y = rect.top();
                    while y < rect.bottom() {
                        let mut col = 0i32;
                        let mut x = rect.left();
                        while x < rect.right() {
                            if (row + col) % 2 == 0 {
                                let sq = egui::Rect::from_min_max(
                                    egui::pos2(x, y),
                                    egui::pos2(
                                        (x + cell).min(rect.right()),
                                        (y + cell).min(rect.bottom()),
                                    ),
                                );
                                painter.rect_filled(sq, 0.0, Color32::from_gray(58));
                            }
                            col += 1;
                            x += cell;
                        }
                        row += 1;
                        y += cell;
                    }
                    match texture {
                        Some(texture) => {
                            let sz = texture.size_vec2();
                            let avail = (max - 12.0).min(176.0);
                            let scale = (avail / sz.x.max(sz.y)).min(1.0);
                            let disp = egui::vec2(sz.x * scale, sz.y * scale);
                            let dst = egui::Rect::from_center_size(rect.center(), disp);
                            painter.image(
                                texture.id(),
                                dst,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                Color32::WHITE,
                            );
                            painter.rect_stroke(
                                dst,
                                0.0,
                                egui::Stroke::new(1.0, Color32::from_rgb(0x5A, 0x5E, 0x66)),
                                egui::StrokeKind::Inside,
                            );
                        }
                        None => {
                            painter.text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "no preview",
                                egui::FontId::proportional(12.0),
                                Color32::from_gray(170),
                            );
                        }
                    }
                });
        });
    }

    fn draw_actions(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(!self.busy, |ui| {
            ui.label(RichText::new("Installed theme").strong());
            if crate::install::recorded_settings(&crate::live_paths().0).is_some() {
                ui.label(
                    RichText::new(
                        "Recorded install present: lifecycle acts LIVE after confirmation.",
                    )
                    .weak(),
                );
            } else {
                ui.label(
                    RichText::new(
                        "Sandbox only: previews run under TEMP/opencode; nothing on the host is modified.",
                    )
                    .weak(),
                );
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Revert").clicked() {
                    self.pending = Some(ConfirmKind::Revert);
                }
                if ui.button("Repair").clicked() {
                    self.pending = Some(ConfirmKind::Repair);
                }
                if ui.button("Uninstall").clicked() {
                    self.pending = Some(ConfirmKind::Uninstall);
                }
                if ui.button("Refresh cache").clicked() {
                    self.pending = Some(ConfirmKind::Refresh);
                }
            });
            #[cfg(feature = "live-installer")]
            {
                ui.add_space(4.0);
                let install = egui::Button::new(
                    RichText::new("Install ARC")
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(danger());
                if ui.add_sized([292.0, 36.0], install).clicked() {
                    self.pending = Some(ConfirmKind::LiveInstall);
                }
                ui.label(
                    RichText::new("Writes to this PC for real after confirmation.").weak(),
                );
            }
            ui.add_space(4.0);
            ui.label(RichText::new("Sandbox preview").strong());
            ui.horizontal_wrapped(|ui| {
                if ui.button("Build install preview").clicked() {
                    self.pending = Some(ConfirmKind::Install);
                }
                if ui.button("Build apply preview").clicked() {
                    self.pending = Some(ConfirmKind::Apply);
                }
            });
            let toggle = if self.show_advanced {
                "Developer -"
            } else {
                "Developer +"
            };
            if ui.button(toggle).clicked() {
                self.show_advanced = !self.show_advanced;
            }
            if self.show_advanced {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Merge only").clicked() {
                        self.pending = Some(ConfirmKind::Merge);
                    }
                    if ui.button("Task on").clicked() {
                        self.pending = Some(ConfirmKind::TaskOn);
                    }
                    if ui.button("Task off").clicked() {
                        self.pending = Some(ConfirmKind::TaskOff);
                    }
                    if ui.button("Refresh worker").clicked() {
                        self.pending = Some(ConfirmKind::RefreshWorker);
                    }
                });
            }
        });
    }

    fn draw_output(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Output").strong());
            let toggle = if self.show_output { "Hide" } else { "Show" };
            if ui.button(toggle).clicked() {
                self.show_output = !self.show_output;
            }
            if let Some(action) = &self.last_action {
                ui.label(RichText::new(format!("last: {action}")).weak());
            }
        });
        if self.show_output {
            egui::ScrollArea::vertical()
                .max_height(170.0)
                .show(ui, |ui| {
                    if self.last_output.is_empty() && self.last_error.is_none() {
                        ui.label(RichText::new("No action has run yet.").weak());
                    } else {
                        ui.monospace(self.last_output.as_str());
                    }
                });
        }
    }
}

impl eframe::App for ArcInstallerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll(ctx);
        self.confirm_modal(ctx);
        egui::CentralPanel::default().show(ctx, |ui| self.draw(ui));
    }
}

pub fn launch(settings: Settings) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ArcInstaller")
            .with_inner_size([760.0, 600.0])
            .with_min_inner_size([640.0, 480.0])
            .with_resizable(true),
        ..Default::default()
    };
    eframe::run_native(
        "ArcInstaller",
        options,
        Box::new(
            move |cc| -> Result<Box<dyn eframe::App>, Box<dyn std::error::Error + Send + Sync>> {
                Ok(Box::new(ArcInstallerApp::new(cc, settings)))
            },
        ),
    )
    .map_err(|err| anyhow::anyhow!("{err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_table_has_all_five_with_vanilla_default() {
        let ids: Vec<_> = VARIANTS.iter().map(|v| v.0).collect();
        assert_eq!(
            ids,
            vec!["arc", "dark-grey", "arc-symbolic", "neutral-brown", "neutral-grey"]
        );
        assert_eq!(ids, crate::VARIANTS.to_vec());
        assert!(VARIANTS[0].2, "vanilla ARC is the featured preset");
        assert_eq!(variant_label("arc"), "Vanilla ARC");
        assert_eq!(variant_label("neutral-grey"), "ARC Neutral Grey");
    }

    #[test]
    fn universal_brightness_prefers_dark_then_blue() {
        assert_eq!(universal_brightness(0, -60), -60);
        assert_eq!(universal_brightness(-40, 0), -40);
        assert_eq!(universal_brightness(0, 0), 0);
        assert_eq!(universal_brightness(42, -17), -17);
    }

    #[test]
    fn project_settings_preserves_variant_and_syncs_axes() {
        let mut settings = Settings::default();
        settings.variant = "dark-grey".to_owned();
        settings.blue = 0;
        settings.dark = -60;
        let projected = project_settings(&settings);
        assert_eq!(projected.variant, "dark-grey");
        assert_eq!(projected.blue, -60);
        assert_eq!(projected.dark, -60);
        // Fresh default stays Vanilla ARC.
        assert_eq!(project_settings(&Settings::default()).variant, "arc");
        // Legacy alias canonicalizes.
        let mut legacy = Settings::default();
        legacy.variant = "symbolic".to_owned();
        legacy.blue = -20;
        assert_eq!(project_settings(&legacy).variant, "arc-symbolic");
    }

    #[test]
    fn lifecycle_titles_do_not_claim_sandbox() {
        for kind in [
            ConfirmKind::Apply,
            ConfirmKind::Revert,
            ConfirmKind::Repair,
            ConfirmKind::Uninstall,
            ConfirmKind::Refresh,
        ] {
            assert!(!kind.title().contains("sandbox"), "{kind:?}");
        }
        assert_eq!(ConfirmKind::RefreshWorker.action(), "refresh-worker");
    }

    #[cfg(feature = "live-installer")]
    #[test]
    fn live_install_maps_to_install_action() {
        assert_eq!(ConfirmKind::LiveInstall.action(), "install");
        assert!(ConfirmKind::LiveInstall.title().contains("LIVE"));
        assert!(confirm_scope(ConfirmKind::LiveInstall).contains("LIVE"));
        assert!(confirm_scope(ConfirmKind::Install).contains("Sandbox"));
    }

    #[test]
    fn confirmations_map_to_registered_actions() {
        let allowed = [
            "install",
            "uninstall",
            "apply",
            "revert",
            "repair",
            "status",
            "refresh",
            "merge",
            "task-on",
            "task-off",
            "refresh-worker",
            "verify",
        ];
        let kinds = [
            ConfirmKind::Install,
            ConfirmKind::Apply,
            ConfirmKind::Revert,
            ConfirmKind::Repair,
            ConfirmKind::Uninstall,
            ConfirmKind::Refresh,
            ConfirmKind::Merge,
            ConfirmKind::TaskOn,
            ConfirmKind::TaskOff,
            ConfirmKind::RefreshWorker,
        ];
        for kind in kinds {
            assert!(allowed.contains(&kind.action()), "{}", kind.action());
        }
    }

    #[test]
    fn adjustment_range_is_signed_and_includes_identity() {
        let range = -100i16..=100i16;
        assert!(range.contains(&-100));
        assert!(range.contains(&0));
        assert!(range.contains(&100));
        assert!(!range.contains(&101));
        assert!(!range.contains(&-101));
    }

    #[test]
    fn sandbox_scope_is_stated() {
        assert!(scope_text().contains("Sandbox"));
        assert!(scope_text().contains("no host files"));
    }
}
