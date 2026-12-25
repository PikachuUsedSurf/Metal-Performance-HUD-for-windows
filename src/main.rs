//! iOS HUD Helper — the window, built with GPUI (the UI framework behind the Zed editor).
//!
//! Three steps, one button each:
//!   1. Show the Developer Mode switch on the device.
//!   2. Unlock Settings → Developer (where the Graphics HUD switch lives).
//!   3. Launch a game with the Metal Performance HUD turned on.

// In release builds on Windows, don't open a black console window next to the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ddi;
mod device;
mod worker;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Theme, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use device::{AppInfo, DeviceInfo, DeviceStatus};
use worker::{LogKind, Msg, Worker};

fn main() {
    // Both the device library and the downloader use this encryption library.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| { // assets = the icons
        gpui_kit::init(cx);
        Theme::sync_system_appearance(None, cx); // dark or light, like Windows
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(620.), px(820.)), cx))),
            titlebar: Some(TitlebarOptions { title: Some("iOS HUD Helper".into()), ..Default::default() }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| HudHelper::new(window, cx)))
            .detach_and_log_err(cx);
        cx.activate(true);
    });
}

struct HudHelper {
    worker: Worker,
    busy: bool,
    devices: Vec<DeviceInfo>,
    selected: usize,
    status: Option<DeviceStatus>,
    apps: Vec<AppInfo>,
    search: Entity<InputState>,
    chosen_app: Option<String>,
    close_first: bool,
    log: Vec<(LogKind, String)>,
    log_scroll: ScrollHandle,
    progress: Option<(String, f32)>,
}

impl HudHelper {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search…"));
        cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify()).detach(); // re-filter while typing

        let worker = Worker::new();
        // Apply messages from background jobs as they arrive.
        let inbox = worker.inbox.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(msg) = inbox.recv().await {
                if this.update(cx, |app, cx| app.handle(msg, cx)).is_err() {
                    break; // window closed
                }
            }
        })
        .detach();

        let mut app = Self {
            worker,
            busy: false,
            devices: Vec::new(),
            selected: 0,
            status: None,
            apps: Vec::new(),
            search,
            chosen_app: None,
            close_first: true,
            log: Vec::new(),
            log_scroll: ScrollHandle::new(),
            progress: None,
        };
        app.refresh_devices();
        app
    }

    fn device(&self) -> Option<DeviceInfo> {
        self.devices.get(self.selected).cloned()
    }

    // ----- Button actions: each one starts a background job -----

    fn refresh_devices(&mut self) {
        self.busy = true;
        self.worker.spawn(|rep| async move {
            let devices = device::list_devices(&rep).await?;
            let first = devices.first().cloned();
            rep.send(Msg::Devices(devices));
            if let Some(dev) = first {
                let status = device::status(&dev).await?;
                rep.send(Msg::Status(dev.udid, status));
            }
            Ok(())
        });
    }

    /// Runs a job for the selected device, then re-checks its status.
    fn run_on_device<F, Fut>(&mut self, job: F)
    where
        F: FnOnce(DeviceInfo, worker::Reporter) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = anyhow::Result<()>> + 'static,
    {
        let Some(dev) = self.device() else { return };
        self.busy = true;
        self.worker.spawn(|rep| async move {
            let result = job(dev.clone(), rep.clone()).await;
            if let Ok(status) = device::status(&dev).await {
                rep.send(Msg::Status(dev.udid.clone(), status));
            }
            result
        });
    }

    fn check_status(&mut self) {
        self.run_on_device(|_, _| async { Ok(()) });
    }

    fn reveal_developer_mode(&mut self) {
        self.run_on_device(|dev, rep| async move { device::reveal_developer_mode(&dev, &rep).await });
    }

    fn unlock_menu(&mut self) {
        self.run_on_device(|dev, rep| async move { device::unlock_developer_menu(&dev, &rep).await });
    }

    fn load_apps(&mut self) {
        self.run_on_device(|dev, rep| async move {
            let apps = device::list_apps(&dev).await?;
            rep.log(format!("Found {} apps.", apps.len()));
            rep.send(Msg::Apps(apps));
            Ok(())
        });
    }

    fn chosen(&self) -> Option<&AppInfo> {
        self.apps.iter().find(|a| Some(&a.bundle_id) == self.chosen_app.as_ref())
    }

    fn launch(&mut self) {
        let Some(app) = self.chosen().cloned() else { return };
        let close_first = self.close_first;
        self.run_on_device(move |dev, rep| async move { device::launch_with_hud(&dev, &app, close_first, &rep).await });
    }

    /// Applies one message from a background job.
    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Log(kind, text) => {
                self.log.push((kind, text));
                self.log_scroll.scroll_to_bottom(); // keep the newest message in view
            }
            Msg::Devices(devices) => {
                let old = self.device().map(|d| d.udid);
                self.devices = devices;
                self.selected = old
                    .and_then(|udid| self.devices.iter().position(|d| d.udid == udid))
                    .unwrap_or(0);
                self.status = None;
                if self.devices.is_empty() {
                    self.apps.clear();
                }
            }
            Msg::Status(udid, status) => {
                if self.device().is_some_and(|d| d.udid == udid) {
                    self.status = Some(status);
                }
            }
            Msg::Apps(apps) => self.apps = apps,
            Msg::Progress(p) => self.progress = p,
            Msg::Finished => self.busy = false,
        }
        cx.notify(); // redraw
    }
}

// ----- Drawing -----

fn card(cx: &App) -> Div {
    v_flex()
        .gap_1()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
}

fn step_title(number: &str, title: &str, done: bool, cx: &App) -> impl IntoElement {
    let badge = if done { Tag::success().child("Done") } else { Tag::primary().child(number.to_owned()) };
    h_flex().gap_2().mb_1().child(badge).child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title.to_owned()))
        .text_color(cx.theme().foreground)
}

fn yes_no(value: Option<bool>, yes: &'static str, no: &'static str) -> Tag {
    match value {
        Some(true) => Tag::success().child(yes),
        Some(false) => Tag::danger().child(no),
        None => Tag::secondary().child("Checking…"),
    }
}

fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_sm().text_color(cx.theme().muted_foreground).child(text.into())
}

impl Render for HudHelper {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.device().is_some() && !self.busy;
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                v_flex()
                    .id("main")
                    .flex_1()
                    .p_4()
                    .gap_3()
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .child(div().text_2xl().font_weight(FontWeight::BOLD).child("iOS HUD Helper"))
                            .child(hint("Turn on Apple's Metal Performance HUD on your iPhone or iPad, from Windows.", cx)),
                    )
                    .child(self.device_card(cx))
                    .child(self.step_one(ready, cx))
                    .child(self.step_two(ready, cx))
                    .child(self.step_three(ready, cx)),
            )
            .child(self.activity_log(cx))
    }
}

impl HudHelper {
    fn device_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = card(cx).child(
            h_flex()
                .justify_between()
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Device"))
                .child(
                    Button::new("refresh")
                        .label(if self.busy { "Working…" } else { "Refresh" })
                        .loading(self.busy)
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.refresh_devices();
                            cx.notify();
                        })),
                ),
        );

        if self.devices.is_empty() {
            return body.child(if self.busy {
                hint("Looking for devices…", cx)
            } else {
                v_flex()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("No iPhone or iPad found."))
                    .child(hint("1. Install iTunes or the \"Apple Devices\" app (they include Apple's USB drivers).", cx))
                    .child(hint("2. Connect your device with a cable and unlock it.", cx))
                    .child(hint("3. If it asks \"Trust This Computer?\", tap Trust. Then press Refresh.", cx))
            });
        }

        // One button per device; the selected one is highlighted.
        let mut picker = h_flex().gap_2().flex_wrap();
        for (i, dev) in self.devices.iter().enumerate() {
            let button = Button::new(("device", i)).label(dev.label()).on_click(cx.listener(move |this, _, _, cx| {
                if this.selected != i {
                    this.selected = i;
                    this.status = None;
                    this.apps.clear();
                    this.chosen_app = None;
                    this.check_status();
                }
                cx.notify();
            }));
            picker = picker.child(if i == self.selected { button.primary() } else { button.outline() });
        }

        let status = self.status.clone().unwrap_or_default();
        body = body
            .child(picker)
            .child(h_flex().gap_2().mt_2().child("Developer Mode").child(yes_no(status.developer_mode, "On", "Off")))
            .child(h_flex().gap_2().child("Developer menu").child(yes_no(status.menu_unlocked, "Unlocked", "Locked")));

        if let Some((label, fraction)) = &self.progress {
            body = body
                .child(hint(format!("{label}… {:.0}%", fraction * 100.0), cx))
                .child(Progress::new("progress").value(fraction * 100.0));
        }
        body
    }

    fn step_one(&self, ready: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let done = self.status.as_ref().and_then(|s| s.developer_mode) == Some(true);
        let body = card(cx).child(step_title("1", "Turn on Developer Mode", done, cx));
        if done {
            return body.child(hint("Developer Mode is on. You can skip this step.", cx));
        }
        body.child(hint(
            "Click the button, then on your device go to Settings → Privacy & Security → Developer Mode, \
             turn it on and restart. After the restart, unlock it and tap \"Turn On\".",
            cx,
        ))
        .child(
            h_flex().mt_2().child(
                Button::new("reveal")
                    .primary()
                    .label("Show Developer Mode switch")
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reveal_developer_mode();
                        cx.notify();
                    })),
            ),
        )
    }

    fn step_two(&self, ready: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let done = self.status.as_ref().and_then(|s| s.menu_unlocked) == Some(true);
        let mut body = card(cx).child(step_title("2", "Unlock the Developer menu", done, cx));
        if !done {
            body = body.child(hint(
                "Downloads Apple's developer files (about 20 MB, only the first time) and installs them on \
                 your device. This is the same thing a Mac with Xcode does.",
                cx,
            ));
        }
        let button = Button::new("unlock")
            .label(if done { "Check again" } else { "Unlock Developer menu" })
            .disabled(!ready)
            .on_click(cx.listener(|this, _, _, cx| {
                this.unlock_menu();
                cx.notify();
            }));
        body.child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child("On your device: Settings → Developer → Graphics HUD → turn on \"Show Graphics HUD\"."),
        )
        .child(hint("The menu locks again when the device restarts. Just click this button again.", cx))
        .child(h_flex().mt_2().child(if done { button.outline() } else { button.primary() }))
    }

    fn step_three(&self, ready: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = card(cx)
            .child(step_title("3", "Launch a game with the HUD", false, cx))
            .child(hint("Some games only show the HUD when they're started this way. Pick a game and launch it from here.", cx));

        let mut row = h_flex().gap_2().mt_2().child(
            Button::new("load-apps")
                .label(if self.apps.is_empty() { "Load my apps" } else { "Reload apps" })
                .disabled(!ready)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.load_apps();
                    cx.notify();
                })),
        );
        if !self.apps.is_empty() {
            row = row.child(div().flex_1().child(Input::new(&self.search)));
        }
        body = body.child(row);
        if self.apps.is_empty() {
            return body;
        }

        let search = self.search.read(cx).value().to_lowercase();
        let mut list = v_flex().id("apps").max_h(px(240.)).overflow_y_scrollbar();
        for (i, app) in self
            .apps
            .iter()
            .filter(|a| search.is_empty() || a.name.to_lowercase().contains(&search) || a.bundle_id.to_lowercase().contains(&search))
            .enumerate()
        {
            let bundle_id = app.bundle_id.clone();
            let button = Button::new(("app", i))
                .accessibility_label(app.name.clone())
                .child(h_flex().w_full().gap_3().child(app.name.clone()).child(div().opacity(0.6).child(app.version.clone())))
                .tooltip(app.bundle_id.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chosen_app = Some(bundle_id.clone());
                    cx.notify();
                }));
            list = list.child(if self.chosen_app.as_ref() == Some(&app.bundle_id) { button.primary() } else { button.ghost() });
        }

        let chosen = self.chosen().map(|a| a.name.clone());
        body.child(list)
            .child(
                Checkbox::new("close-first")
                    .label("Close the game first if it's already open (recommended)")
                    .checked(self.close_first)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.close_first = *checked;
                        cx.notify();
                    })),
            )
            .child(
                h_flex().mt_2().child(
                    Button::new("launch")
                        .primary()
                        .label(match &chosen {
                            Some(name) => format!("Launch {name} with HUD"),
                            None => "Pick a game above".to_owned(),
                        })
                        .disabled(!ready || chosen.is_none())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.launch();
                            cx.notify();
                        })),
                ),
            )
    }

    fn activity_log(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut lines = v_flex()
            .id("log")
            .flex_1()
            .gap_1()
            .overflow_y_scroll()
            .track_scroll(&self.log_scroll)
            .vertical_scrollbar(&self.log_scroll);
        if self.log.is_empty() {
            lines = lines.child(hint("Messages about what the app is doing will show up here.", cx));
        }
        for (kind, text) in &self.log {
            let color = match kind {
                LogKind::Info => cx.theme().foreground,
                LogKind::Success => cx.theme().success,
                LogKind::Error => cx.theme().danger,
            };
            lines = lines.child(div().text_sm().text_color(color).child(text.clone()));
        }

        v_flex()
            .h(px(150.))
            .p_3()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Activity"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("copy").ghost().label("Copy").on_click(cx.listener(|this, _, _, cx| {
                                let text: Vec<&str> = this.log.iter().map(|(_, t)| t.as_str()).collect();
                                cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n")));
                            })))
                            .child(Button::new("clear").ghost().label("Clear").on_click(cx.listener(|this, _, _, cx| {
                                this.log.clear();
                                cx.notify();
                            }))),
                    ),
            )
            .child(lines)
    }
}
