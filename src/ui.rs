use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle};
use crate::merge::RgbaImage;

use crate::Settings;

const PREVIEW_NAME: &str = "imageres.dll.mun";

const GLOW_HELP: &str = "0 off \u{00b7} 100 strongest halo behind icons";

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
        glow: settings.glow.clamp(0, 100),
    }
}

fn confirm_summary(settings: &Settings) -> String {
    format!(
        "Theme: {} · Brightness {:+} · Glow {}",
        variant_label(&settings.variant),
        settings.dark,
        settings.glow
    )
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
    preview_key: Option<(String, i16, i16, i16)>,
    preview_error: Option<String>,
    preview_rx: Option<Receiver<((String, i16, i16, i16), Result<RgbaImage, String>)>>,
    preview_failed: Option<(String, i16, i16, i16)>,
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
            self.settings.glow,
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
        let summary = confirm_summary(&self.settings);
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
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Glow").strong());
            ui.add_enabled_ui(self.settings.glow != crate::DEFAULT_GLOW, |ui| {
                if ui.button("Reset to default").clicked() {
                    self.settings.glow = crate::DEFAULT_GLOW;
                    self.status = "Ready".to_owned();
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("Off");
            let mut g = self.settings.glow;
            let r = ui.add_enabled(
                !self.busy,
                egui::Slider::new(&mut g, 0..=100).show_value(false),
            );
            ui.label(format!("{g}"));
            ui.label("Strongest");
            if r.changed() {
                self.settings.glow = g;
                self.status = "Ready".to_owned();
            }
        });
        ui.label(RichText::new(GLOW_HELP).weak());
        if let Some(rec) = &self.recorded {
            let installed_v = universal_brightness(rec.blue, rec.dark);
            if rec.variant != self.settings.variant
                || installed_v != self.settings.dark
                || rec.glow != self.settings.glow
            {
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
            if self.settings.dark == 0 && self.settings.glow == 0 {
                ui.label(
                    RichText::new(
                        "Before and After are identical at Brightness +0 and Glow 0 - drag a slider to see the change.",
                    )
                    .weak(),
                );
            } else {
                ui.label(
                    RichText::new(format!(
                        "After shows {} at Brightness {:+} · Glow {}.",
                        variant_label(&self.settings.variant),
                        self.settings.dark,
                        self.settings.glow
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
    // One fixed default size that fits the whole main view. The window
    // stays exactly that size until the user resizes it by hand.
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ArcInstaller")
            .with_inner_size([980.0, 880.0])
            .with_min_inner_size([760.0, 600.0])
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
        settings.glow = 72;
        let projected = project_settings(&settings);
        assert_eq!(projected.variant, "dark-grey");
        assert_eq!(projected.blue, -60);
        assert_eq!(projected.dark, -60);
        assert_eq!(projected.glow, 72);
        // Fresh default stays Vanilla ARC at the default glow.
        assert_eq!(project_settings(&Settings::default()).variant, "arc");
        assert_eq!(project_settings(&Settings::default()).glow, 35);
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
    fn glow_range_help_and_confirm_summary() {
        let range = 0i16..=100;
        assert!(range.contains(&0));
        assert!(range.contains(&35));
        assert!(range.contains(&100));
        assert!(!range.contains(&101));
        assert!(!range.contains(&-1));
        assert_eq!(GLOW_HELP, "0 off \u{00b7} 100 strongest halo behind icons");
        let mut s = Settings::default();
        s.dark = -20;
        s.glow = 62;
        let text = confirm_summary(&s);
        assert!(text.contains("Brightness -20"), "{text}");
        assert!(text.contains("Glow 62"), "{text}");
    }

    #[test]
    fn preview_scope_is_stated() {
        assert!(scope_text().contains("Preview only"));
        assert!(scope_text().contains("no system files"));
    }
}
