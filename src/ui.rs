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
            Self::Install => "Preview install",
            Self::Apply => "Apply built theme",
            Self::Revert => "Restore originals",
            Self::Repair => "Repair",
            Self::Uninstall => "Uninstall ARC",
            Self::Refresh => "Refresh icons",
            Self::Merge => "Build theme files",
            Self::TaskOn => "Turn on boot repair",
            Self::TaskOff => "Turn off boot repair",
            Self::RefreshWorker => "Refresh worker preview",
            #[cfg(feature = "live-installer")]
            Self::LiveInstall => "Install ARC",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::Install => {
                "Runs the full install against a copy of the system files. Nothing on this PC changes."
            }
            Self::Apply => {
                "Applies the built theme files. With a recorded install this acts on this PC; otherwise it runs against a copy. Brightness changes take effect on Install."
            }
            Self::Revert => {
                "Restores the recorded Windows originals. With a recorded install this acts on this PC; otherwise it runs against a copy."
            }
            Self::Repair => {
                "Re-applies the recorded theme if the live files drifted. With a recorded install this acts on this PC; otherwise it runs against a copy."
            }
            Self::Uninstall => {
                "Restores stock Windows icons and removes ARC from this PC. With a recorded install this acts on this PC; otherwise it runs against a copy."
            }
            Self::Refresh => {
                "Clears the icon cache and restarts Explorer so icons update now. With a recorded install this acts on this PC; otherwise it only rehearses the plan."
            }
            Self::Merge => "Builds the merged theme files against a copy only.",
            Self::TaskOn => {
                "Preview only: would register a task that repairs the theme shortly after boot. Nothing is registered."
            }
            Self::TaskOff => {
                "Preview only: would remove the boot-time repair task. Nothing is removed."
            }
            Self::RefreshWorker => {
                "Preview only: would clear the icon cache and restart Explorer as the logged-on user. Nothing happens."
            }
            #[cfg(feature = "live-installer")]
            Self::LiveInstall => {
                "Installs the selected ARC theme on this PC, records the install, then refreshes the icon cache and restarts Explorer so the icons change at once."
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

fn badge_text(recorded: &Option<Settings>) -> String {
    match recorded {
        Some(s) => format!(
            "Installed: {} at brightness {:+}",
            variant_label(&s.variant),
            universal_brightness(s.blue, s.dark)
        ),
        None => "Not installed yet".to_owned(),
    }
}

#[cfg(test)]
#[allow(unused_variables)]
fn confirm_scope(kind: ConfirmKind) -> &'static str {
    #[cfg(feature = "live-installer")]
    if kind == ConfirmKind::LiveInstall {
        return "LIVE install: real files on this PC will change.";
    }
    scope_text()
}

fn scope_text() -> &'static str {
    "Preview only: no system files are changed."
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
    preview_rx: Option<Receiver<((String, i16, i16), Result<RgbaImage, String>)>>,
    preview_failed: Option<(String, i16, i16)>,
    live_badge: String,
    recorded: Option<Settings>,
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
        let recorded = crate::install::recorded_settings(&crate::live_paths().0);
        let live_badge = badge_text(&recorded);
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
            preview_rx: None,
            preview_failed: None,
            live_badge,
            recorded,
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
                    self.recorded = crate::install::recorded_settings(&crate::live_paths().0);
                    self.live_badge = badge_text(&self.recorded);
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

    #[cfg(feature = "live-installer")]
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

        // Collect a finished background load, if any. A result for a stale
        // variant is dropped; the current variant loads next.
        if self.preview_rx.is_some() {
            let outcome = match self.preview_rx.as_ref().unwrap().try_recv() {
                Ok(v) => Some(v),
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(50));
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            self.preview_rx = None;
            if let Some((rkey, res)) = outcome {
                if rkey.0 == self.settings.variant {
                    match res {
                        Ok(rgba) => {
                            self.base = Some((rkey.0, rgba));
                            self.preview_error = None;
                            self.preview_failed = None;
                        }
                        Err(err) => {
                            self.preview_error = Some(err);
                            self.preview_failed = Some(key.clone());
                        }
                    }
                }
            }
        }

        if self.preview_failed.as_ref() == Some(&key) {
            return;
        }

        if self.base.as_ref().map(|b| b.0.as_str()) != Some(self.settings.variant.as_str()) {
            self.base = None;
            self.before_texture = None;
            self.after_texture = None;
            // Load off the UI thread: payload decode plus PE rebuild must
            // never block the first paint or a variant switch.
            let (tx, rx) = mpsc::channel();
            self.preview_rx = Some(rx);
            let variant = self.settings.variant.clone();
            let load_key = key.clone();
            let wake = ctx.clone();
            std::thread::spawn(move || {
                let res = load_base(&variant).map_err(|err| format!("{err:#}"));
                let _ = tx.send((load_key, res));
                wake.request_repaint();
            });
            return;
        }

        // Base image is ready: brightness adjustment is cheap and local.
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
            "Theme: {} · Brightness {:+}",
            variant_label(&self.settings.variant),
            self.settings.dark
        );
        #[cfg(feature = "live-installer")]
        let recorded_present = self.recorded.is_some();
        #[cfg(feature = "live-installer")]
        let live_now = kind == ConfirmKind::LiveInstall
            || (recorded_present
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
                } else if recorded_present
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
                if self.busy {
                    ui.label(RichText::new("working...").weak());
                }
                if let Some(err) = &self.last_error {
                    ui.colored_label(danger(), format!("Last error: {err}"));
                }
            });
    }

    fn draw_theme(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Theme").strong());
        for (id, label, featured) in VARIANTS {
            let selected = self.settings.variant == id;
            let _ = featured;
            let text = if selected {
                format!("\u{2713} {label}")
            } else {
                label.to_owned()
            };
            let clicked = ui.add_enabled_ui(!self.busy, |ui| {
                ui.selectable_value(&mut self.settings.variant, id.to_owned(), text)
                    .clicked()
            });
            if clicked.inner {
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
            let r = ui.add_enabled(
                !self.busy,
                egui::Slider::new(&mut v, -100..=100).show_value(false),
            );
            ui.label(format!("{:+}", v));
            ui.label("Brighter");
            if r.changed() {
                self.settings.blue = v;
                self.settings.dark = v;
                self.status = "Ready".to_owned();
            }
        });
        ui.label(
            RichText::new("-100 darker \u{00b7} 0 original \u{00b7} +100 brighter.").weak(),
        );
        if let Some(rec) = &self.recorded {
            let installed_v = universal_brightness(rec.blue, rec.dark);
            if rec.variant != self.settings.variant || installed_v != self.settings.dark {
                ui.label(
                    RichText::new(format!(
                        "Installed now: {} at brightness {:+}. Press Install ARC to switch.",
                        variant_label(&rec.variant),
                        installed_v
                    ))
                    .weak(),
                );
            }
        }
    }

    fn draw_preview(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Preview").strong());
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.view, View::Compare, "Compare");
            ui.selectable_value(&mut self.view, View::Before, "Before");
            ui.selectable_value(&mut self.view, View::After, "After");
        });
        if let Some(err) = &self.preview_error {
            ui.colored_label(danger(), format!("Preview unavailable: {err}"));
            if ui.button("Retry").clicked() {
                self.preview_key = None;
                self.preview_failed = None;
                self.preview_rx = None;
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
                                egui::Stroke::new(1.0_f32, Color32::from_rgb(0x5A, 0x5E, 0x66)),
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
            let installed = self.recorded.is_some();
            #[cfg(feature = "live-installer")]
            {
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
                    RichText::new(
                        "Applies the selected theme and updates your icons right away.",
                    )
                    .weak(),
                );
            }
            if installed {
                ui.add_space(4.0);
                if ui.button("Restore original icons").clicked() {
                    self.pending = Some(ConfirmKind::Uninstall);
                }
                ui.label(
                    RichText::new("Returns to stock Windows icons and removes ARC.")
                        .weak(),
                );
            }
            ui.add_space(6.0);
            let toggle = if self.show_advanced {
                "Advanced -"
            } else {
                "Advanced +"
            };
            if ui.button(toggle).clicked() {
                self.show_advanced = !self.show_advanced;
            }
            if self.show_advanced {
                ui.label(RichText::new("Diagnostics").strong());
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Check status").clicked() {
                        self.spawn_status(ui.ctx(), "status");
                    }
                    if ui.button("Verify").clicked() {
                        self.spawn_status(ui.ctx(), "verify");
                    }
                    if ui.button("Refresh icons").clicked() {
                        self.pending = Some(ConfirmKind::Refresh);
                    }
                });
                ui.label(RichText::new("Recovery").strong());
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
                });
                ui.label(RichText::new("Tinkering").strong());
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Preview install").clicked() {
                        self.pending = Some(ConfirmKind::Install);
                    }
                    if ui.button("Apply built theme").clicked() {
                        self.pending = Some(ConfirmKind::Apply);
                    }
                    if ui.button("Merge only").clicked() {
                        self.pending = Some(ConfirmKind::Merge);
                    }
                });
                ui.horizontal_wrapped(|ui| {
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
            ui.label(RichText::new("Details").strong());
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
    // Compact relaxed default: the old-days small window feel (the
    // legacy WinForms form was 560 wide). Resizable, so the two-pane
    // view scrolls at this size and grows by hand when wanted.
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ArcInstaller")
            .with_inner_size([600.0, 540.0])
            .with_min_inner_size([500.0, 440.0])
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
    fn user_facing_text_never_mentions_sandbox() {
        for kind in [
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
        ] {
            assert!(
                !kind.title().to_ascii_lowercase().contains("sandbox"),
                "{kind:?} title"
            );
            assert!(
                !kind.detail().to_ascii_lowercase().contains("sandbox"),
                "{kind:?} detail"
            );
        }
        assert!(!scope_text().to_ascii_lowercase().contains("sandbox"));
        assert_eq!(ConfirmKind::RefreshWorker.action(), "refresh-worker");
    }

    #[cfg(feature = "live-installer")]
    #[test]
    fn live_install_maps_to_install_action() {
        assert_eq!(ConfirmKind::LiveInstall.action(), "install");
        assert_eq!(ConfirmKind::LiveInstall.title(), "Install ARC");
        assert!(confirm_scope(ConfirmKind::LiveInstall).contains("LIVE"));
        assert!(confirm_scope(ConfirmKind::Install).contains("Preview only"));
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
    fn preview_scope_is_stated() {
        assert!(scope_text().contains("Preview only"));
        assert!(scope_text().contains("no system files"));
    }

    // Headless screenshot renderer: drives the real draw path through an
    // egui Context with no window, no GL, and no desktop, tessellates, and
    // rasterizes on CPU. Inert unless ARC_SCREENSHOT_OUT is set, e.g.:
    //   $env:ARC_SCREENSHOT_OUT = "docs/screenshots/rust-main.png"
    //   cargo test --lib render_main_screenshot_offscreen_when_requested
    #[test]
    fn render_main_screenshot_offscreen_when_requested() {
        let Ok(out_path) = std::env::var("ARC_SCREENSHOT_OUT") else {
            return;
        };
        use std::collections::HashMap;
        use std::io::Write as _;

        let (w, h) = (600usize, 540usize);
        let ctx = egui::Context::default();
        ctx.set_visuals(egui::Visuals::dark());
        let mut style = (*ctx.style()).clone();
        style.text_styles.insert(
            egui::TextStyle::Heading,
            egui::FontId::proportional(17.0),
        );
        style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(12.5));
        style.text_styles.insert(
            egui::TextStyle::Button,
            egui::FontId::proportional(12.5),
        );
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        ctx.set_style(style);

        let mut settings = Settings::default();
        settings.blue = -50;
        settings.dark = -50;
        let settings = project_settings(&settings);
        let recorded = crate::install::recorded_settings(&crate::live_paths().0);
        let live_badge = badge_text(&recorded);
        let mut app = ArcInstallerApp {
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
            preview_rx: None,
            preview_failed: None,
            live_badge,
            recorded,
            last_was_live: false,
        };

        let mut textures: HashMap<egui::epaint::TextureId, ColorImage> = HashMap::new();
        let mut primitives = None;
        for frame in 0..80u32 {
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w as f32, h as f32),
            ));
            input.viewports.insert(
                egui::ViewportId::ROOT,
                egui::ViewportInfo {
                    native_pixels_per_point: Some(1.0),
                    ..Default::default()
                },
            );
            input.time = Some(frame as f64 / 60.0);
            input.predicted_dt = 1.0 / 60.0;
            let out = ctx.run(input, |ctx| {
                app.poll(ctx);
                app.confirm_modal(ctx);
                egui::CentralPanel::default().show(ctx, |ui| app.draw(ui));
            });
            for (id, delta) in out.textures_delta.set {
                let egui::epaint::ImageData::Color(img) = delta.image;
                match delta.pos {
                    None => {
                        textures.insert(id, (*img).clone());
                    }
                    Some(pos) => {
                        if let Some(dst) = textures.get_mut(&id) {
                            let (ox, oy) = (pos[0], pos[1]);
                            let (dw, dh) = (dst.size[0], dst.size[1]);
                            let (sw, sh) = (img.size[0], img.size[1]);
                            for y in 0..sh {
                                for x in 0..sw {
                                    let (dx, dy) = (ox + x, oy + y);
                                    if dx < dw && dy < dh {
                                        dst.pixels[dy * dw + dx] = img.pixels[y * sw + x];
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for id in out.textures_delta.free {
                textures.remove(&id);
            }
            if app.before_texture.is_some() && frame >= 2 {
                primitives = Some(ctx.tessellate(out.shapes, 1.0));
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let prims = primitives.expect("preview textures never became ready");

        let panel = ctx.style().visuals.panel_fill;
        let init = [
            panel.r() as f32 / 255.0,
            panel.g() as f32 / 255.0,
            panel.b() as f32 / 255.0,
            1.0,
        ];
        let mut canvas = vec![init; w * h];
        let sample = |img: &ColorImage, u: f32, v: f32| -> [f32; 4] {
            let tw = img.size[0] as f32;
            let th = img.size[1] as f32;
            let x = (u * (tw - 1.0)).clamp(0.0, tw - 1.0);
            let y = (v * (th - 1.0)).clamp(0.0, th - 1.0);
            let (x0, y0) = (x.floor() as usize, y.floor() as usize);
            let (x1, y1) = (
                (x0 + 1).min(img.size[0] - 1),
                (y0 + 1).min(img.size[1] - 1),
            );
            let (fx, fy) = (x - x0 as f32, y - y0 as f32);
            let c = |xx: usize, yy: usize| {
                let p = img.pixels[yy * img.size[0] + xx];
                [
                    p.r() as f32 / 255.0,
                    p.g() as f32 / 255.0,
                    p.b() as f32 / 255.0,
                    p.a() as f32 / 255.0,
                ]
            };
            let (c00, c10, c01, c11) = (c(x0, y0), c(x1, y0), c(x0, y1), c(x1, y1));
            std::array::from_fn(|i| {
                let t0 = c00[i] * (1.0 - fx) + c10[i] * fx;
                let t1 = c01[i] * (1.0 - fx) + c11[i] * fx;
                t0 * (1.0 - fy) + t1 * fy
            })
        };
        for prim in &prims {
            let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive else {
                continue;
            };
            let Some(tex) = textures.get(&mesh.texture_id) else {
                continue;
            };
            let clip = prim.clip_rect;
            let cx0 = clip.min.x.max(0.0) as i32;
            let cy0 = clip.min.y.max(0.0) as i32;
            let cx1 = (clip.max.x.ceil() as i32).min(w as i32);
            let cy1 = (clip.max.y.ceil() as i32).min(h as i32);
            for tri in mesh.indices.chunks_exact(3) {
                let a = &mesh.vertices[tri[0] as usize];
                let b = &mesh.vertices[tri[1] as usize];
                let c = &mesh.vertices[tri[2] as usize];
                let minx = (a.pos.x.min(b.pos.x).min(c.pos.x).floor() as i32).max(cx0);
                let maxx = (a.pos.x.max(b.pos.x).max(c.pos.x).ceil() as i32).min(cx1);
                let miny = (a.pos.y.min(b.pos.y).min(c.pos.y).floor() as i32).max(cy0);
                let maxy = (a.pos.y.max(b.pos.y).max(c.pos.y).ceil() as i32).min(cy1);
                let denom =
                    (b.pos.y - c.pos.y) * (a.pos.x - c.pos.x) + (c.pos.x - b.pos.x) * (a.pos.y - c.pos.y);
                if denom.abs() < 1e-9 {
                    continue;
                }
                for py in miny..maxy {
                    for px in minx..maxx {
                        let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                        let w0 = ((b.pos.y - c.pos.y) * (fx - c.pos.x)
                            + (c.pos.x - b.pos.x) * (fy - c.pos.y))
                            / denom;
                        let w1 = ((c.pos.y - a.pos.y) * (fx - c.pos.x)
                            + (a.pos.x - c.pos.x) * (fy - c.pos.y))
                            / denom;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                            continue;
                        }
                        let uv = egui::Pos2::new(
                            w0 * a.uv.x + w1 * b.uv.x + w2 * c.uv.x,
                            w0 * a.uv.y + w1 * b.uv.y + w2 * c.uv.y,
                        );
                        let vc = [
                            w0 * a.color.r() as f32 + w1 * b.color.r() as f32
                                + w2 * c.color.r() as f32,
                            w0 * a.color.g() as f32 + w1 * b.color.g() as f32
                                + w2 * c.color.g() as f32,
                            w0 * a.color.b() as f32 + w1 * b.color.b() as f32
                                + w2 * c.color.b() as f32,
                            w0 * a.color.a() as f32 + w1 * b.color.a() as f32
                                + w2 * c.color.a() as f32,
                        ];
                        let vc = [
                            vc[0] / 255.0,
                            vc[1] / 255.0,
                            vc[2] / 255.0,
                            vc[3] / 255.0,
                        ];
                        let tx = sample(tex, uv.x, uv.y);
                        let src = [vc[0] * tx[0], vc[1] * tx[1], vc[2] * tx[2], vc[3] * tx[3]];
                        let dst = &mut canvas[py as usize * w + px as usize];
                        let inv = 1.0 - src[3];
                        dst[0] = src[0] + dst[0] * inv;
                        dst[1] = src[1] + dst[1] * inv;
                        dst[2] = src[2] + dst[2] * inv;
                        dst[3] = src[3] + dst[3] * inv;
                    }
                }
            }
        }

        let mut rgba = vec![0u8; w * h * 4];
        let (mut sum, mut sumsq) = (0f64, 0f64);
        for (i, p) in canvas.iter().enumerate() {
            let a = p[3].clamp(0.0, 1.0);
            let un = |v: f32| {
                if a > 0.003 {
                    (v / a).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            rgba[i * 4] = (un(p[0]) * 255.0).round() as u8;
            rgba[i * 4 + 1] = (un(p[1]) * 255.0).round() as u8;
            rgba[i * 4 + 2] = (un(p[2]) * 255.0).round() as u8;
            rgba[i * 4 + 3] = (a * 255.0).round() as u8;
            let lum = 0.299 * rgba[i * 4] as f64
                + 0.587 * rgba[i * 4 + 1] as f64
                + 0.114 * rgba[i * 4 + 2] as f64;
            sum += lum;
            sumsq += lum * lum;
        }
        let n = (w * h) as f64;
        let mean = sum / n;
        let sd = (sumsq / n - mean * mean).max(0.0).sqrt();
        eprintln!("offscreen render: mean={mean:.1} sd={sd:.1} prims={}", prims.len());
        assert!(sd > 12.0, "rendered screenshot looks blank (sd={sd:.1})");

        fn crc_update(mut crc: u32, bytes: &[u8]) -> u32 {
            for &b in bytes {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
                }
            }
            crc
        }
        fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(ty);
            out.extend_from_slice(data);
            let crc = crc_update(crc_update(0xFFFF_FFFF, ty), data) ^ 0xFFFF_FFFF;
            out.extend_from_slice(&crc.to_be_bytes());
        }
        let mut raw = Vec::with_capacity((w * 4 + 1) * h);
        for y in 0..h {
            raw.push(0u8);
            raw.extend_from_slice(&rgba[y * w * 4..(y + 1) * w * 4]);
        }
        let mut enc =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&raw).expect("zlib write");
        let idat = enc.finish().expect("zlib finish");
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&(w as u32).to_be_bytes());
        ihdr.extend_from_slice(&(h as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &idat);
        chunk(&mut png, b"IEND", &[]);
        std::fs::write(&out_path, &png).expect("write screenshot png");
        eprintln!("wrote {out_path} ({} bytes)", png.len());
    }
}
