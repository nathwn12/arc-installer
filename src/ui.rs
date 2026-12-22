//! ArcInstaller window, on Rune. One `State`, one `view` fn; background
//! work (install actions, preview decode) runs on threads and reports back
//! through mpsc channels consumed in `poll`, woken via the setup `Waker`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use rune::tok::{self, motion, type_};
use rune::{AppSpec, Color, Cursor, Cx, Drag, El, Key, KeyEvent, Phase, Pixels, ScrollSpec, SurfaceFit, Tx, Waker, col, el, row, text};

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

fn accent() -> Color {
    // #2B6CA8: white text on this accent is 5.51:1 (WCAG AA).
    Color::srgb_u8(0x2B, 0x6C, 0xA8)
}

fn panel() -> Color {
    Color::srgb_u8(0x2D, 0x2D, 0x30)
}

fn danger() -> Color {
    // #BE332B: white text on this red is 5.68:1 (WCAG AA).
    Color::srgb_u8(0xBE, 0x33, 0x2B)
}

fn accent_text() -> Color {
    // #7FB3E6 on panel #2D2D30 is 6.21:1 (WCAG AA). The fill accent as
    // text on charcoal is only 2.49:1, so text on dark uses this lift.
    Color::srgb_u8(0x7F, 0xB3, 0xE6)
}

fn danger_text() -> Color {
    // #FF8A80 on panel #2D2D30 is 6.01:1 (WCAG AA); the fill red as
    // text on charcoal is only 2.42:1.
    Color::srgb_u8(0xFF, 0x8A, 0x80)
}

fn healthy() -> Color {
    Color::srgb_u8(0x4C, 0xAF, 0x50)
}

fn warned() -> Color {
    Color::srgb_u8(0xD7, 0xA4, 0x3C)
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

#[cfg(all(test, feature = "live-installer"))]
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

/// Embedded per-variant preview icons (assets/preview-{variant}.png):
/// the payload store's group `#3` largest member, extracted ahead of time
/// so the first paint shows the preview immediately instead of waiting on
/// the full payload decompress plus a theme-PE transplant. Regenerate
/// with `ArcInstaller preview --variant <id> --blue 0 --dark 0 --out assets/preview-<id>.png`
/// (explicit zero brightness: the CLI would otherwise inherit the recorded
/// install's brightness and bake the adjustment into the asset)
/// whenever the payload is rebuilt; the drift test below enforces this.
fn preview_asset(variant: &str) -> Option<&'static [u8]> {
    match variant {
        "arc" => Some(include_bytes!("../assets/preview-arc.png")),
        "dark-grey" => Some(include_bytes!("../assets/preview-dark-grey.png")),
        "arc-symbolic" => Some(include_bytes!("../assets/preview-arc-symbolic.png")),
        "neutral-brown" => Some(include_bytes!("../assets/preview-neutral-brown.png")),
        "neutral-grey" => Some(include_bytes!("../assets/preview-neutral-grey.png")),
        _ => None,
    }
}

fn load_base(variant: &str) -> anyhow::Result<RgbaImage> {
    if let Some(png) = preview_asset(variant) {
        if let Some((w, h, px)) = crate::png::decode(png) {
            return Ok(RgbaImage::new(w, h, px));
        }
    }
    // Fallback (no embedded preview for this variant): the original
    // stock-read + theme-PE transplant decode.
    let stock = crate::payload::stock_bytes(PREVIEW_NAME)?;
    let theme = crate::payload::theme_pe(variant, PREVIEW_NAME, &stock)?;
    crate::merge::preview(&theme)
}

/// Publish `rgba` into a preview slot. The slot's `Pixels` handle is
/// stable for the window's lifetime (created once in `State::new`):
/// `set` on the same handle reuses its atlas slot, while a fresh handle
/// per publish forces a new slot allocation + full upload every frame
/// (the egui UI's `set_texture` reused one `TextureHandle` the same
/// way). This is Rune's documented streaming path.
fn publish(pixels: &Pixels, rgba: &RgbaImage) {
    pixels.set(rgba.w, rgba.h, rgba.px.clone());
}

/// Clear a preview slot (`size() == (0, 0)` shows "no preview") without
/// replacing its stable handle.
fn clear_preview(pixels: &Pixels) {
    pixels.set(0, 0, Vec::new());
}

/// 20x20 checkerboard tile (10px cells, rgb(58) on transparent), tiled
/// behind the preview images like the previous UI's painted checker.
fn checkerboard() -> Pixels {
    let side = 20u32;
    let mut px = vec![0u8; (side * side * 4) as usize];
    for y in 0..side {
        for x in 0..side {
            if (x / 10 + y / 10) % 2 == 0 {
                let i = ((y * side + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[58, 58, 58, 255]);
            }
        }
    }
    let p = Pixels::new();
    p.set(side, side, px);
    p
}

struct State {
    settings: Settings,
    busy: bool,
    receiver: Option<Receiver<anyhow::Result<String>>>,
    job_cancel: Option<Arc<AtomicBool>>,
    progress_rx: Option<Receiver<String>>,
    cancellable: bool,
    pending: Option<ConfirmKind>,
    view: View,
    show_advanced: bool,
    show_output: bool,
    status: String,
    last_action: Option<String>,
    last_output: String,
    last_error: Option<String>,
    base: Option<(String, RgbaImage)>,
    // Stable preview handles, published via `set` (see `publish`),
    // never replaced, so Rune reuses the atlas slot across drags.
    before: Pixels,
    after: Pixels,
    checker: Pixels,
    preview_key: Option<(String, i16, i16)>,
    preview_error: Option<String>,
    preview_rx: Option<Receiver<((String, i16, i16), Result<RgbaImage, String>)>>,
    preview_failed: Option<(String, i16, i16)>,
    live_badge: String,
    recorded: Option<Settings>,
    last_was_live: bool,
    waker: Option<Waker>,
}

impl State {
    fn new(settings: Settings) -> Self {
        let settings = project_settings(&settings);
        let recorded = crate::install::recorded_settings(&crate::live_paths().0);
        let live_badge = badge_text(&recorded);
        Self {
            settings,
            busy: false,
            receiver: None,
            job_cancel: None,
            progress_rx: None,
            cancellable: false,
            pending: None,
            view: View::Compare,
            show_advanced: false,
            show_output: false,
            status: "Ready".to_owned(),
            last_action: None,
            last_output: String::new(),
            last_error: None,
            base: None,
            before: Pixels::new(),
            after: Pixels::new(),
            checker: checkerboard(),
            preview_key: None,
            preview_error: None,
            preview_rx: None,
            preview_failed: None,
            live_badge,
            recorded,
            last_was_live: false,
            waker: None,
        }
    }

    /// Whether confirming `kind` now would act on the real install:
    /// LiveInstall always; Apply/Revert/Repair/Uninstall/Refresh iff a
    /// recorded install exists; everything else is a sandbox preview.
    fn live_now(&self, kind: ConfirmKind) -> bool {
        #[cfg(feature = "live-installer")]
        {
            kind == ConfirmKind::LiveInstall
                || (self.recorded.is_some()
                    && matches!(
                        kind,
                        ConfirmKind::Apply
                            | ConfirmKind::Revert
                            | ConfirmKind::Repair
                            | ConfirmKind::Uninstall
                            | ConfirmKind::Refresh
                    ))
        }
        #[cfg(not(feature = "live-installer"))]
        {
            let _ = kind;
            false
        }
    }

    fn confirm_pending(&mut self) {
        let Some(kind) = self.pending.take() else {
            return;
        };
        #[cfg(feature = "live-installer")]
        {
            if self.live_now(kind) {
                let action = kind.action();
                self.spawn_live_kind(action);
            } else {
                self.spawn(kind.action());
            }
        }
        #[cfg(not(feature = "live-installer"))]
        self.spawn(kind.action());
    }

    /// Start cooperative progress/cancel wiring for one worker run.
    /// Only the build-based actions (install, merge) are cancellable;
    /// the flag is cleared again once the worker reports it is applying.
    fn begin_job(&mut self, action: &str) -> Option<crate::Job> {
        let (ptx, prx) = mpsc::channel();
        let flag = Arc::new(AtomicBool::new(false));
        self.job_cancel = Some(flag.clone());
        self.progress_rx = Some(prx);
        self.cancellable = matches!(action, "install" | "merge");
        Some(crate::Job {
            cancel: flag,
            progress: Some(ptx),
            wake: self.waker.clone(),
        })
    }

    fn clear_job(&mut self) {
        self.job_cancel = None;
        self.progress_rx = None;
        self.cancellable = false;
    }

    fn spawn(&mut self, action: &'static str) {
        if self.busy {
            return;
        }
        let settings = self.settings.clone();
        let (tx, rx) = mpsc::channel();
        let wake = self.waker.clone();
        let job = self.begin_job(action);
        self.receiver = Some(rx);
        self.busy = true;
        self.last_action = Some(action.to_owned());
        self.last_error = None;
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<String> {
                let (root, system) = crate::demo_paths()?;
                crate::run_job(action, &settings, &root, &system, false, job.as_ref())
            })();
            let _ = tx.send(outcome);
            if let Some(w) = wake {
                w();
            }
        });
    }

    #[cfg(feature = "live-installer")]
    fn spawn_live_kind(&mut self, action: &'static str) {
        if self.busy {
            return;
        }
        let settings = self.settings.clone();
        let (tx, rx) = mpsc::channel();
        let wake = self.waker.clone();
        let job = self.begin_job(action);
        self.receiver = Some(rx);
        self.busy = true;
        self.last_action = Some(action.to_owned());
        self.last_was_live = true;
        self.last_error = None;
        std::thread::spawn(move || {
            let outcome = (|| -> anyhow::Result<String> {
                let (root, system) = crate::live_paths();
                crate::security::preflight(&system)?;
                crate::run_job(action, &settings, &root, &system, true, job.as_ref())
            })();
            let _ = tx.send(outcome);
            if let Some(w) = wake {
                w();
            }
        });
    }

    fn spawn_status(&mut self, action: &'static str) {
        // status/verify are read-only: run them against the LIVE paths so
        // the answer reflects the real install, not a fresh sandbox copy.
        if self.busy {
            return;
        }
        let settings = self.settings.clone();
        let (tx, rx) = mpsc::channel();
        let wake = self.waker.clone();
        let job = self.begin_job(action);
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
                    crate::run_job(action, &settings, &root, &system, true, job.as_ref())
                } else {
                    let (root, system) = crate::demo_paths()?;
                    crate::run_job(action, &settings, &root, &system, false, job.as_ref())
                }
            })();
            let _ = tx.send(outcome);
            if let Some(w) = wake {
                w();
            }
        });
    }

    /// Consume one action result, if any. True when state changed.
    fn poll_receiver(&mut self) -> bool {
        let Some(rx) = self.receiver.as_ref() else {
            return false;
        };
        match rx.try_recv() {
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
                self.clear_job();
                true
            }
            Ok(Err(err)) => {
                let text = format!("{err:#}");
                if text == crate::CANCELLED {
                    self.last_output = "Cancelled by user during theme build. The new theme was not applied; run Install again to finish.".to_owned();
                    self.last_error = None;
                    self.status = format!(
                        "{} cancelled",
                        self.last_action.as_deref().unwrap_or("Action")
                    );
                } else {
                    self.last_output = text.clone();
                    self.last_error = Some(text);
                    self.status =
                        format!("{} failed", self.last_action.as_deref().unwrap_or("Action"));
                }
                self.show_output = true;
                self.last_was_live = false;
                self.busy = false;
                self.receiver = None;
                self.clear_job();
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.last_error = Some("action worker stopped unexpectedly".to_owned());
                self.status = "Action worker failed".to_owned();
                self.show_output = true;
                self.last_was_live = false;
                self.busy = false;
                self.receiver = None;
                self.clear_job();
                true
            }
        }
    }

    /// Drain worker progress lines into the status text. An "Applying"
    /// line ends the cancellable build phase. True on change.
    fn poll_progress(&mut self) -> bool {
        let Some(rx) = self.progress_rx.as_ref() else {
            return false;
        };
        let mut changed = false;
        while let Ok(msg) = rx.try_recv() {
            if msg.starts_with("Applying") {
                self.cancellable = false;
            }
            self.status = msg;
            changed = true;
        }
        changed
    }

    /// Drive the preview image: collect a finished background load, kick
    /// the next one when the base variant is missing, and re-adjust the
    /// after image locally when only brightness changed. True on change.
    fn sync_preview(&mut self) -> bool {
        let key = (
            self.settings.variant.clone(),
            self.settings.blue,
            self.settings.dark,
        );
        if self.preview_key.as_ref() == Some(&key) {
            return false;
        }
        let mut changed = false;

        // Collect a finished background load, if any. A result for a stale
        // variant is dropped; the current variant loads next.
        if self.preview_rx.is_some() {
            let outcome = match self.preview_rx.as_ref().unwrap().try_recv() {
                Ok(v) => Some(v),
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            self.preview_rx = None;
            changed = true;
            if let Some((rkey, res)) = outcome {
                if rkey.0 == self.settings.variant {
                    match res {
                        Ok(rgba) => {
                            publish(&self.before, &rgba);
                            self.base = Some((rkey.0, rgba));
                            self.preview_error = None;
                            self.preview_failed = None;
                        }
                        Err(err) => {
                            self.preview_error = Some(err);
                            self.preview_failed = Some(rkey);
                        }
                    }
                }
            }
        }

        if self.preview_failed.as_ref() == Some(&key) {
            return changed;
        }

        if self.base.as_ref().map(|b| b.0.as_str()) != Some(self.settings.variant.as_str()) {
            self.base = None;
            clear_preview(&self.before);
            clear_preview(&self.after);
            // Load off the UI thread: payload decode plus PE rebuild must
            // never block the first paint or a variant switch.
            let (tx, rx) = mpsc::channel();
            self.preview_rx = Some(rx);
            let variant = self.settings.variant.clone();
            let load_key = key.clone();
            let wake = self.waker.clone();
            std::thread::spawn(move || {
                let res = load_base(&variant).map_err(|err| format!("{err:#}"));
                let _ = tx.send((load_key, res));
                if let Some(w) = wake {
                    w();
                }
            });
            return true;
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
            // Move the adjusted buffer (no second clone) into the
            // stable handle; see `publish`.
            self.after.set(adjusted.w, adjusted.h, adjusted.px);
            // Commit the key only after a successful load, so a transient
            // failure retries instead of poisoning the preview.
            self.preview_key = Some(key);
            changed = true;
        }
        changed
    }
}

fn setup(s: &mut State, waker: Waker) {
    s.waker = Some(waker);
}

fn poll(s: &mut State, _t: f64, _tx: &mut Tx) -> bool {
    // Progress first, so a completion landing in the same tick wins.
    let c = s.poll_progress();
    let a = s.poll_receiver();
    let b = s.sync_preview();
    a || b || c
}

fn on_key(s: &mut State, e: &KeyEvent, _tx: &mut Tx) -> bool {
    if s.pending.is_some() && e.key == Key::Escape {
        s.pending = None;
        true
    } else if s.pending.is_some() && e.key == Key::Enter {
        s.confirm_pending();
        true
    } else {
        false
    }
}

const HEADING: rune::TextStyle = rune::TextStyle::new(17.0, 600.0);
const STRONG: rune::TextStyle = rune::TextStyle::new(12.5, 600.0);
const BODY_T: rune::TextStyle = rune::TextStyle::new(12.5, 400.0);

fn sep(t: &tok::Theme) -> El {
    el().w_full().h(1.0).fill(t.separator)
}

/// A small filled button: keyed, labelled, disabled-aware.
fn btn(
    key: &str,
    label: &str,
    fill: Color,
    fg: Color,
    disabled: bool,
    on_press: impl Fn(&mut State) + 'static,
) -> El {
    // Disabled controls get no press handler at all (El::disabled dims and
    // de-focuses, but a disabled button must also not accept presses).
    let mut e = el()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .disabled(disabled)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .px(16.0)
        .py(8.0)
        .radius(6.0)
        .fill(fill)
        .center()
        .child(text(label.to_owned()).font(type_::LABEL).color(fg));
    if !disabled {
        e = e.on_press(on_press);
    }
    e
}

fn header(s: &State, t: &tok::Theme) -> El {
    row()
        .key("header")
        .w_full()
        .gap(8.0)
        .items_center()
        .child(text("ArcInstaller").font(HEADING).color(t.text))
        .child(text(s.live_badge.clone()).font(BODY_T).color(t.text_secondary).wrap())
}

fn status_panel(s: &State, t: &tok::Theme) -> El {
    let color = if s.busy {
        warned()
    } else if s.last_error.is_some() {
        danger()
    } else {
        healthy()
    };
    let mut inner = col()
        .key("status-inner")
        .w_full()
        .gap(2.0)
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(text("\u{25CF}").font(type_::LABEL).color(color))
                .child(text(s.status.clone()).font(STRONG).color(t.text)),
        );
    if s.busy {
        inner = inner.child(text("working...").font(BODY_T).color(t.text_secondary));
        if s.cancellable {
            inner = inner.child(btn(
                "job-cancel",
                "Cancel",
                t.control_off,
                t.text,
                false,
                |st: &mut State| {
                    if let Some(c) = &st.job_cancel {
                        c.store(true, Ordering::SeqCst);
                    }
                    st.cancellable = false;
                    st.status = "Cancelling...".to_owned();
                },
            ));
        }
    }
    if let Some(err) = &s.last_error {
        inner = inner.child(
            text(format!("Last error: {err}"))
                .font(BODY_T)
                .color(danger_text())
                .wrap(),
        );
    }
    col()
        .key("status-panel")
        .w_full()
        .padding(8.0)
        .radius(6.0)
        .fill(panel())
        .child(inner)
}

fn slider_el(s: &State, t: &tok::Theme) -> El {
    // 124px (not 150): with the Darker/value/Brighter labels and gaps the row
    // must fit the left column's content width without clipping "Brighter".
    let (w, h, kd, bar) = (124.0, 28.0, 18.0, 4.0);
    let travel = w - kd;
    let frac = ((s.settings.dark as f32 + 100.0) / 200.0).clamp(0.0, 1.0);
    row()
        .key("brightness-row")
        .gap(8.0)
        .items_center()
        .child(text("Darker").font(BODY_T).color(t.text))
        .child(
            el()
                .key("brightness-slider")
                .role("slider")
                .label("Brightness")
                .disabled(s.busy)
                .focusable(true)
                .range_value(s.settings.dark as f64, -100.0, 100.0)
                .range_step(1.0)
                .on_step(|st: &mut State, delta: i32, _tx: &mut Tx| {
                    if st.busy {
                        return;
                    }
                    let nv = (st.settings.dark as i32 + delta).clamp(-100, 100) as i16;
                    st.settings.blue = nv;
                    st.settings.dark = nv;
                    st.status = "Ready".to_owned();
                })
                .on_step_limit(|st: &mut State, max: bool, _tx: &mut Tx| {
                    if st.busy {
                        return;
                    }
                    let nv = if max { 100 } else { -100 };
                    st.settings.blue = nv;
                    st.settings.dark = nv;
                    st.status = "Ready".to_owned();
                })
                .on_set_value(|st: &mut State, v: f64, _tx: &mut Tx| {
                    if st.busy {
                        return;
                    }
                    let nv = v.round().clamp(-100.0, 100.0) as i16;
                    st.settings.blue = nv;
                    st.settings.dark = nv;
                    st.status = "Ready".to_owned();
                })
                .size(w, h)
                .motion(motion::SNAPPY)
                .on_drag(move |st: &mut State, d: &mut Drag, tx: &mut Tx| {
                    if st.busy {
                        return;
                    }
                    let to_val = |x: f32| -> i16 {
                        let f = ((x - kd / 2.0) / travel).clamp(0.0, 1.0);
                        (f * 200.0 - 100.0).round().clamp(-100.0, 100.0) as i16
                    };
                    match d.phase {
                        Phase::Down => {
                            d.data = st.settings.dark as f32;
                            let knob =
                                kd / 2.0 + ((st.settings.dark as f32 + 100.0) / 200.0) * travel;
                            if (d.x - knob).abs() > kd / 2.0 + 3.0 {
                                let nv = to_val(d.x);
                                st.settings.blue = nv;
                                st.settings.dark = nv;
                                st.status = "Ready".to_owned();
                            }
                        }
                        Phase::Move => {
                            let knob = kd / 2.0 + ((d.data + 100.0) / 200.0) * travel;
                            let grab = if (d.start_x - knob).abs() <= kd / 2.0 + 3.0 {
                                d.start_x - knob
                            } else {
                                0.0
                            };
                            let nv = to_val(d.x - grab);
                            st.settings.blue = nv;
                            st.settings.dark = nv;
                            st.status = "Ready".to_owned();
                            tx.instant();
                        }
                        Phase::Up => {
                            if d.cancelled() {
                                let nv = d.data as i16;
                                st.settings.blue = nv;
                                st.settings.dark = nv;
                            }
                        }
                    }
                })
                .child(
                    el()
                        .key("slider-track")
                        .size(w, bar)
                        .absolute(0.0, (h - bar) / 2.0)
                        .radius(bar / 2.0)
                        .fill(t.control_off),
                )
                .child(
                    el()
                        .key("slider-fill")
                        .size(kd / 2.0 + frac * travel, bar)
                        .absolute(0.0, (h - bar) / 2.0)
                        .radius(bar / 2.0)
                        .fill(accent()),
                )
                .child(
                    el()
                        .key("slider-knob")
                        .size(kd, kd)
                        .absolute(frac * travel, (h - kd) / 2.0)
                        .radius(kd / 2.0)
                        .fill(Color::WHITE)
                        .border(0.5, t.card_border)
                        .shadow(1.0, 3.0, t.knob_shadow),
                ),
        )
        .child(text(format!("{:+}", s.settings.dark)).font(BODY_T).color(t.text).w(30.0))
        .child(text("Brighter").font(BODY_T).color(t.text))
}

fn left_column(s: &State, t: &tok::Theme) -> El {
    let mut left = col().key("left").w_full().gap(8.0);
    left = left.child(text("Theme").font(STRONG).color(t.text));
    for (id, label, _featured) in VARIANTS {
        let selected = s.settings.variant == id;
        let row_text = if selected {
            format!("\u{2713} {label}")
        } else {
            label.to_owned()
        };
        let mut r = el()
            .key(format!("variant-{id}"))
            .role("button")
            .label(label)
            .checked(selected)
            .disabled(s.busy)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .w_full()
            .px(16.0)
            .py(8.0)
            .radius(6.0)
            .child(
                text(row_text)
                    .font(BODY_T)
                    .color(if selected { Color::WHITE } else { t.text }),
            );
        if selected {
            r = r.fill(accent());
        }
        if !s.busy {
            r = r.on_press(move |st: &mut State| {
                st.settings.variant = id.to_owned();
                st.status = "Ready".to_owned();
            });
        }
        left = left.child(r);
    }
    left = left.child(el().h(6.0));
    left = left.child(
        row()
            .key("brightness-head")
            .w_full()
            .gap(8.0)
            .items_center()
            .child(text("Brightness").font(STRONG).color(t.text).grow(1.0))
            // Inset ring: this button sits flush at the scroll column's
            // right edge, where the default outset ring would clip.
            .child(
                btn(
                    "reset-brightness",
                    "Reset to original",
                    t.control_off,
                    if s.settings.dark != 0 { t.text } else { t.text_secondary },
                    s.settings.dark == 0,
                    |st: &mut State| {
                        if st.settings.dark != 0 {
                            st.settings.blue = 0;
                            st.settings.dark = 0;
                            st.status = "Ready".to_owned();
                        }
                    },
                )
                .focus_ring(2.0, -1.0, accent_text()),
            ),
    );
    left = left.child(slider_el(s, t));
    left = left.child(
        text("-100 darker \u{00b7} 0 original \u{00b7} +100 brighter.")
            .font(BODY_T)
            .color(t.text_secondary)
            .wrap(),
    );
    if let Some(rec) = &s.recorded {
        let installed_v = universal_brightness(rec.blue, rec.dark);
        if rec.variant != s.settings.variant || installed_v != s.settings.dark {
            left = left.child(
                text(format!(
                    "Installed now: {} at brightness {:+}. Press Install ARC to switch.",
                    variant_label(&rec.variant),
                    installed_v
                ))
                .font(BODY_T)
                .color(t.text_secondary)
                .wrap(),
            );
        }
    }
    left = left.child(sep(t));
    left = left.child(actions_column(s, t));
    left
}

fn actions_column(s: &State, t: &tok::Theme) -> El {
    let mut col_el = col().key("actions").w_full().gap(8.0);
    #[cfg(feature = "live-installer")]
    {
        let mut install = el()
            .key("install-arc")
            .role("button")
            .label("Install ARC")
            .disabled(s.busy)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .w_full()
            .h(36.0)
            .radius(6.0)
            .fill(danger())
            .center()
            .child(text("Install ARC").font(STRONG).color(Color::WHITE));
        if !s.busy {
            install = install.on_press(|st: &mut State| {
                st.pending = Some(ConfirmKind::LiveInstall);
            });
        }
        col_el = col_el.child(install);
        col_el = col_el.child(
            text("Applies the selected theme and updates your icons right away.")
                .font(BODY_T)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    if s.recorded.is_some() {
        col_el = col_el.child(
            btn(
                "restore-original",
                "Restore original icons",
                t.control_off,
                t.text,
                s.busy,
                |st: &mut State| {
                    if !st.busy {
                        st.pending = Some(ConfirmKind::Uninstall);
                    }
                },
            ),
        );
        col_el = col_el.child(
            text("Returns to stock Windows icons and removes ARC.")
                .font(BODY_T)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    let toggle = if s.show_advanced { "Advanced -" } else { "Advanced +" };
    col_el = col_el.child(btn(
        "advanced-toggle",
        toggle,
        t.control_off,
        t.text,
        s.busy,
        |st: &mut State| {
            if !st.busy {
                st.show_advanced = !st.show_advanced;
            }
        },
    ));
    if s.show_advanced {
        col_el = col_el.child(advanced_column(s, t));
    }
    col_el
}

fn ask_btn(key: &str, label: &str, kind: ConfirmKind, s: &State, t: &tok::Theme) -> El {
    btn(key, label, t.control_off, t.text, s.busy, move |st: &mut State| {
        if !st.busy {
            st.pending = Some(kind);
        }
    })
}

fn advanced_column(s: &State, t: &tok::Theme) -> El {
    col()
        .key("advanced")
        .w_full()
        .gap(8.0)
        .child(text("Diagnostics").font(STRONG).color(t.text))
        .child(
            row()
                .key("adv-diagnostics")
                .gap(8.0)
                .child(btn("adv-check-status", "Check status", t.control_off, t.text, s.busy, |st: &mut State| {
                    st.spawn_status("status");
                }))
                .child(btn("adv-verify", "Verify", t.control_off, t.text, s.busy, |st: &mut State| {
                    st.spawn_status("verify");
                }))
                .child(ask_btn("adv-refresh-icons", "Refresh icons", ConfirmKind::Refresh, s, t)),
        )
        .child(text("Recovery").font(STRONG).color(t.text))
        .child(
            row()
                .key("adv-recovery")
                .gap(8.0)
                .child(ask_btn("adv-revert", "Revert", ConfirmKind::Revert, s, t))
                .child(ask_btn("adv-repair", "Repair", ConfirmKind::Repair, s, t))
                .child(ask_btn("adv-uninstall", "Uninstall", ConfirmKind::Uninstall, s, t)),
        )
        .child(text("Tinkering").font(STRONG).color(t.text))
        .child(
            row()
                .key("adv-tinkering-1")
                .gap(8.0)
                .child(ask_btn("adv-preview-install", "Preview install", ConfirmKind::Install, s, t))
                .child(ask_btn("adv-apply", "Apply built theme", ConfirmKind::Apply, s, t))
                .child(ask_btn("adv-merge", "Merge only", ConfirmKind::Merge, s, t)),
        )
        .child(
            row()
                .key("adv-tinkering-2")
                .gap(8.0)
                .child(ask_btn("adv-task-on", "Task on", ConfirmKind::TaskOn, s, t))
                .child(ask_btn("adv-task-off", "Task off", ConfirmKind::TaskOff, s, t))
                .child(ask_btn("adv-refresh-worker", "Refresh worker", ConfirmKind::RefreshWorker, s, t)),
        )
}

fn preview_cell(s: &State, t: &tok::Theme, label: &str, pixels: &Pixels, single: bool) -> El {
    let has = pixels.size().0 > 0;
    let mut frame = el()
        .key(format!("preview-frame-{label}"))
        .w_full()
        .h(176.0)
        .radius(6.0)
        .clip_rounded(6.0)
        .fill(panel())
        .border(1.0, Color::srgb_u8(0x5A, 0x5E, 0x66))
        .pixels_tile(&s.checker, [20.0, 20.0]);
    if has {
        frame = frame.child(el().w_full().h_full().pixels_fit(pixels, SurfaceFit::Fit));
    } else {
        frame = frame.child(
            el()
                .w_full()
                .h_full()
                .center()
                .child(text("no preview").font(BODY_T).color(Color::srgb_u8(170, 170, 170))),
        );
    }
    let mut cell = col()
        .key(format!("preview-cell-{label}"))
        .gap(4.0)
        .child(text(label.to_owned()).font(type_::SECTION).color(t.text))
        .child(frame);
    if !single {
        cell = cell.grow(1.0);
    } else {
        cell = cell.w_full();
    }
    cell
}

fn right_column(s: &State, t: &tok::Theme) -> El {
    let mut right = col().key("right").grow(1.0).shrink().min_h(0.0).gap(8.0);
    right = right.child(text("Preview").font(STRONG).color(t.text));
    let seg = |key: &str, label: &str, view: View| {
        let selected = s.view == view;
        el()
            .key(key.to_owned())
            .role("tab")
            .label(label.to_owned())
            .checked(selected)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(16.0)
            .py(8.0)
            .radius(6.0)
            .fill(if selected { accent() } else { t.control_off })
            .center()
            .on_press(move |st: &mut State| st.view = view)
            .child(
                text(label.to_owned())
                    .font(type_::LABEL)
                    .color(if selected { Color::WHITE } else { t.text }),
            )
    };
    right = right.child(
        row()
            .key("view-segments")
            .gap(8.0)
            .child(seg("view-compare", "Compare", View::Compare))
            .child(seg("view-before", "Before", View::Before))
            .child(seg("view-after", "After", View::After)),
    );
    if let Some(err) = &s.preview_error {
        right = right.child(
            text(format!("Preview unavailable: {err}"))
                .font(BODY_T)
                .color(danger_text())
                .wrap(),
        );
        right = right.child(btn(
            "preview-retry",
            "Retry",
            t.control_off,
            t.text,
            false,
            |st: &mut State| {
                st.preview_key = None;
                st.preview_failed = None;
                st.preview_rx = None;
                st.base = None;
                clear_preview(&st.before);
                clear_preview(&st.after);
            },
        ));
        return right.scroll(ScrollSpec::default());
    }
    let single = s.view != View::Compare;
    let mut cells = row().key("preview-cells").w_full().gap(8.0);
    if s.view != View::After {
        cells = cells.child(preview_cell(s, t, "Before", &s.before, single));
    }
    if s.view != View::Before {
        cells = cells.child(preview_cell(s, t, "After", &s.after, single));
    }
    right = right.child(cells);
    if s.view == View::Compare {
        if s.settings.dark == 0 {
            right = right.child(
                text("Before and After are identical at Brightness +0 - drag the slider or use its arrow keys to see the change.")
                    .font(BODY_T)
                    .color(t.text_secondary)
                    .wrap(),
            );
        } else {
            right = right.child(
                text(format!(
                    "After shows {} at Brightness {:+}.",
                    variant_label(&s.settings.variant),
                    s.settings.dark
                ))
                .font(BODY_T)
                .color(t.text_secondary)
                .wrap(),
            );
        }
    }
    right.scroll(ScrollSpec::default())
}

fn output_section(s: &State, t: &tok::Theme) -> El {
    let mut root = col().key("output-section").w_full().gap(8.0);
    let mut head = row()
        .key("output-head")
        .w_full()
        .gap(8.0)
        .items_center()
        .child(text("Details").font(STRONG).color(t.text))
        .child(btn(
            "output-toggle",
            if s.show_output { "Hide" } else { "Show" },
            t.control_off,
            t.text,
            false,
            |st: &mut State| st.show_output = !st.show_output,
        ));
    if let Some(action) = &s.last_action {
        head = head.child(
            text(format!("last: {action}"))
                .font(BODY_T)
                .color(t.text_secondary),
        );
    }
    root = root.child(head);
    if s.show_output {
        let body = if s.last_output.is_empty() && s.last_error.is_none() {
            "No action has run yet.".to_owned()
        } else {
            s.last_output.clone()
        };
        root = root.child(
            col()
                .key("output-panel")
                .w_full()
                .h(170.0)
                .min_h(0.0)
                .padding(8.0)
                .radius(6.0)
                .fill(panel())
                .scroll(ScrollSpec::default())
                .child(
                    text(body)
                        .font(BODY_T.mono())
                        .color(t.text)
                        .w_full()
                        .wrap(),
                ),
        );
    }
    root
}

fn confirm_overlay(s: &State, t: &tok::Theme) -> El {
    let kind = s.pending.expect("overlay only when pending");
    let live_now = s.live_now(kind);
    let summary = format!(
        "Theme: {} \u{00b7} Brightness {:+}",
        variant_label(&s.settings.variant),
        s.settings.dark
    );
    let confirm_label = if live_now {
        format!("Confirm LIVE {}", kind.action())
    } else {
        format!("Confirm {}", kind.action())
    };
    let card = col()
        .key("confirm-card")
        .w(420.0)
        .padding(16.0)
        .gap(8.0)
        .radius(6.0)
        .fill(panel())
        .border(1.0, t.card_border)
        .child(text(kind.title()).font(HEADING).color(t.text))
        .child(text(kind.detail()).font(BODY_T).color(t.text).w_full().wrap())
        .child(
            text(if live_now {
                "LIVE: this acts on the real install on this PC."
            } else {
                scope_text()
            })
            .font(BODY_T)
            .color(if live_now { danger_text() } else { accent_text() })
            .w_full()
            .wrap(),
        )
        .child(text(summary).font(BODY_T).color(t.text_secondary).wrap())
        .child(sep(t))
        .child(
            row()
                .key("confirm-buttons")
                .gap(8.0)
                .child(btn(
                    "confirm-cancel",
                    "Cancel",
                    t.control_off,
                    t.text,
                    false,
                    |st: &mut State| st.pending = None,
                ))
                .child(btn(
                    "confirm-ok",
                    &confirm_label,
                    if live_now { danger() } else { accent() },
                    Color::WHITE,
                    false,
                    |st: &mut State| st.confirm_pending(),
                )),
        );
    el()
        .key("confirm-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(Color::BLACK.alpha(0.6))
        .on_escape(|st: &mut State, _tx: &mut Tx| st.pending = None)
        .child(card)
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    // Default keyboard focus ring for every focusable control that does
    // not set its own (Rune paints it just outside the border box).
    cx.focus_ring(2.0, 1.0, accent_text());
    let t = tok::theme(true);
    let main = row()
        .key("main")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(8.0)
        .child(
            col()
                .key("left-scroll")
                .w(310.0)
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(left_column(s, &t)),
        )
        .child(right_column(s, &t));
    let body = col()
        .key("body")
        .w_full()
        .h_full()
        .padding(16.0)
        .gap(8.0)
        .fill(t.bg)
        .child(header(s, &t))
        .child(status_panel(s, &t))
        .child(sep(&t))
        .child(main)
        .child(sep(&t))
        .child(output_section(s, &t));
    let mut root = el().key("root").w_full().h_full().fill(t.bg).child(body);
    if s.pending.is_some() {
        root = root.child(confirm_overlay(s, &t));
    }
    root
}

pub fn launch(settings: Settings) -> anyhow::Result<()> {
    // Window/taskbar icon: Rune does not load the exe's icon resource by
    // itself (platform/app_icon.rs), so point it at RT_GROUP_ICON 1 — the
    // id build.rs's winresource set_icon embeds icon/ArcInstaller.ico under.
    #[cfg(target_os = "windows")]
    rune::set_app_icon_resource(1);
    // Compact relaxed default: the old-days small window feel (the
    // legacy WinForms form was 560 wide). 610x760 by default (tall
    // enough that Install ARC and Restore original icons are both
    // fully visible without scrolling at the default size), resizable
    // down to 500x440; Rune runs its lean explicit feature set (see
    // Cargo.toml).
    let spec = AppSpec {
        min_size: Some((500.0, 440.0)),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::without_init("ArcInstaller", (610.0, 760.0), view)
    };
    spec.with_state(State::new(settings))
        // Our own argv carries arc-installer flags (menu, --variant, ...);
        // give Rune an empty argv so its tooling parser never sees them.
        .args(Vec::<String>::new())
        .try_run()
        .map_err(|err| anyhow::anyhow!(err))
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
        assert_eq!(project_settings(&Settings::default()).variant, "arc");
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

    #[test]
    fn preview_publish_reuses_stable_pixels_handles() {
        // Regression: publishing a preview frame must reuse the slot's
        // `Pixels` handle. `set` on the same handle reuses its atlas
        // slot; replacing the handle per publish forced a fresh slot
        // allocation + full upload on every brightness change, which
        // made the preview lag while dragging the slider. The egui UI
        // had the same reuse semantics (`set_texture` kept one
        // `TextureHandle` and called `set` on it).
        let mut st = State::new(Settings::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while st.preview_key.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "preview load timed out"
            );
            st.sync_preview();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(st.before.size(), (256, 256));
        assert_eq!(st.after.size(), (256, 256));
        let before_src = std::sync::Arc::clone(&st.before.source);
        let after_src = std::sync::Arc::clone(&st.after.source);

        // Brightness-only change (a slider drag tick): the after frame
        // republishes onto the same handle, before is untouched.
        st.settings.blue = -50;
        st.settings.dark = -50;
        assert!(st.sync_preview(), "brightness change must republish");
        assert!(
            std::sync::Arc::ptr_eq(&after_src, &st.after.source),
            "after handle replaced on brightness publish"
        );
        assert!(
            std::sync::Arc::ptr_eq(&before_src, &st.before.source),
            "before handle replaced on brightness publish"
        );
        assert_eq!(st.after.size(), (256, 256));

        // Variant switch clears both slots synchronously (next load is
        // in flight), still on the same stable handles.
        st.settings.variant = "dark-grey".to_owned();
        assert!(st.sync_preview(), "variant switch must clear + spawn load");
        assert_eq!(st.before.size(), (0, 0));
        assert_eq!(st.after.size(), (0, 0));
        assert!(
            std::sync::Arc::ptr_eq(&before_src, &st.before.source),
            "before handle replaced on variant clear"
        );
        assert!(
            std::sync::Arc::ptr_eq(&after_src, &st.after.source),
            "after handle replaced on variant clear"
        );
    }

    #[test]
    fn rune_variant_press_and_confirm_open_and_cancel() {
        use rune::{Env, Runtime};
        let state = State::new(Settings::default());
        // Taller than the shipping 610x760 window so the Advanced toggle
        // is inside the left scroll viewport for the pointer presses.
        // (720px stopped being enough once buttons/gaps grew to the
        // 16x10-padding / 8px-spacing sizing.)
        let mut rt = Runtime::new(state, view, (600.0, 900.0), Env::new(true, 2.0));
        rt.frame(0.0);
        let press = |rt: &mut Runtime<State>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("no element {key}"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        };
        press(&mut rt, "variant-dark-grey");
        assert_eq!(rt.state.settings.variant, "dark-grey");
        assert_eq!(rt.state.settings.dark, 0);
        press(&mut rt, "advanced-toggle");
        assert!(rt.state.show_advanced);
        // The Tinkering row sits below the left scroll fold at any sane
        // test height, so open the confirm the way its button does
        // (pending = Some(kind)) and drive the modal itself by pointer.
        rt.update(|s, _| s.pending = Some(ConfirmKind::Install));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.pending, Some(ConfirmKind::Install));
        let card = rt.presented("confirm-card").expect("confirm card presented");
        assert!(card.0[0] >= 0.0 && card.0[2] <= 600.0, "card rect {card:?}");
        press(&mut rt, "confirm-cancel");
        assert_eq!(rt.state.pending, None);
    }

    #[test]
    fn preview_assets_match_payload_decode() {
        for variant in crate::VARIANTS {
            assert!(
                preview_asset(variant).is_some(),
                "missing embedded preview for {variant}: regenerate assets/preview-{variant}.png"
            );
            let asset = load_base(variant).expect("asset decode");
            // Golden path the asset was extracted from: stock read +
            // theme-PE transplant + PE icon selection.
            let stock = crate::payload::stock_bytes(PREVIEW_NAME).expect("stock bytes");
            let theme =
                crate::payload::theme_pe(variant, PREVIEW_NAME, &stock).expect("theme PE");
            let golden = crate::merge::preview(&theme).expect("PE preview decode");
            assert_eq!(
                (asset.w, asset.h),
                (golden.w, golden.h),
                "{variant} preview size (regenerate assets/preview-{variant}.png)"
            );
            assert_eq!(
                asset.px, golden.px,
                "{variant} preview pixels (regenerate assets/preview-{variant}.png)"
            );
        }
    }
}








