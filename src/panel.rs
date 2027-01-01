use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::Local;
use gtk::{gdk, glib, pango, prelude::*};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use niri_ipc::Workspace;
use tokio::{
    runtime,
    sync::{Mutex, Semaphore, mpsc},
};

use crate::{
    Message,
    backend::{self, Audio, AudioAction, Camera, Launch, Metrics, Network, NetworkLink, Privacy},
    bluetooth::{self, Bluetooth, BluetoothStatus},
    config::{ClickAction, Config, Entry, Module},
    icons, tray,
};

const BAR_HEIGHT: i32 = 34;
const NAME: &str = "rail";

#[derive(Default)]
struct State {
    workspaces: Option<Vec<Workspace>>,
    audio: Option<Audio>,
    metrics: Option<Metrics>,
    camera: Option<Camera>,
    network: Option<Network>,
    bluetooth: Option<Bluetooth>,
    privacy: Option<Privacy>,
    tray: Option<tray::Tray>,
}

struct Panel {
    config: Config,
    state: RefCell<State>,
    bars: RefCell<Vec<Bar>>,
    runtime: runtime::Handle,
    focus: mpsc::Sender<u64>,
    adjust_audio: mpsc::Sender<AudioAction>,
    menu_generation: Cell<u64>,
    tray_requests: Arc<Semaphore>,
    menu: RefCell<Option<gtk::Popover>>,
}

struct Bar {
    monitor: gdk::Monitor,
    window: gtk::Window,
    workspaces: gtk::Box,
    privacy: gtk::Box,
    microphone: gtk::Label,
    sharing: gtk::Label,
    camera: gtk::Label,
    clock: gtk::Label,
    cpu: Indicator,
    memory: Indicator,
    volume: Indicator,
    network: Indicator,
    bluetooth: Indicator,
    tray: gtk::Box,
    tray_items: RefCell<Vec<tray::Item>>,
}

pub fn run(config: Config) -> Result<()> {
    glib::set_prgname(Some(NAME));
    gtk::init().context("open the GTK display")?;
    ensure!(
        gtk4_layer_shell::is_supported(),
        "the display does not support Wayland layer shell"
    );
    let display = gdk::Display::default().context("get the GTK display")?;
    icons::register(&display)?;
    install_css(&display);
    let runtime = runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("start the Rail workers")?;

    let (send, mut inbox) = mpsc::channel(32);
    let layout = &config.layout;
    let privacy = layout.contains(Module::Privacy);
    let clock = layout.contains(Module::Clock);
    let metrics = layout.contains(Module::Sysinfo);
    let network = layout.contains(Module::Network);
    let systray = layout.contains(Module::Systray);
    if layout.contains(Module::Workspaces) {
        runtime.spawn(backend::workspace_events(send.clone()));
    }
    if layout.contains(Module::Volume) {
        runtime.spawn(backend::audio_events(send.clone()));
    }
    if privacy {
        runtime.spawn(backend::privacy_events(send.clone()));
    }
    if metrics || network || privacy {
        runtime.spawn(backend::periodic(send.clone(), metrics, network, privacy));
    }
    if layout.contains(Module::Bluetooth) {
        runtime.spawn(bluetooth::events(send.clone()));
    }
    if systray {
        runtime.spawn(tray::events(send.clone()));
    }

    let (focus, mut focuses) = mpsc::channel(8);
    runtime.spawn(async move {
        while let Some(id) = focuses.recv().await {
            if let Err(error) = backend::focus(id).await {
                eprintln!("rail: focus workspace. {error:#}");
            }
        }
    });
    let (adjust_audio, mut audio_actions) = mpsc::channel(8);
    runtime.spawn(async move {
        let lock = Arc::new(Mutex::new(()));
        while let Some(action) = audio_actions.recv().await {
            match backend::change_audio(lock.clone(), action).await {
                Ok(audio) => {
                    if send.send(Message::Audio(audio)).await.is_err() {
                        return;
                    }
                }
                Err(error) => eprintln!("rail: adjust audio. {error:#}"),
            }
        }
    });

    let panel = Rc::new(Panel {
        config,
        state: RefCell::default(),
        bars: RefCell::default(),
        runtime: runtime.handle().clone(),
        focus,
        adjust_audio,
        menu_generation: Cell::new(0),
        tray_requests: Arc::new(Semaphore::new(4)),
        menu: RefCell::new(None),
    });
    let monitors = display.monitors();
    panel.sync_monitors(&monitors);
    let weak = Rc::downgrade(&panel);
    monitors.connect_items_changed(move |monitors, _, _, _| {
        if let Some(panel) = weak.upgrade() {
            panel.sync_monitors(monitors);
        }
    });
    if systray {
        let weak = Rc::downgrade(&panel);
        gtk::IconTheme::for_display(&display).connect_changed(move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(panel) = weak.upgrade() {
                    let state = panel.state.borrow();
                    for bar in panel.bars.borrow().iter() {
                        bar.tray_items.borrow_mut().clear();
                        bar.update_tray(&panel, state.tray.as_ref());
                    }
                }
            });
        });
    }
    let weak = Rc::downgrade(&panel);
    glib::MainContext::default().spawn_local(async move {
        while let Some(message) = inbox.recv().await {
            let Some(panel) = weak.upgrade() else { return };
            panel.update(message);
        }
    });
    if clock {
        let weak = Rc::downgrade(&panel);
        glib::timeout_add_local(Duration::from_secs(1), move || {
            let Some(panel) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            for bar in panel.bars.borrow().iter() {
                bar.update_clock(&panel.config.clock_format);
            }
            glib::ControlFlow::Continue
        });
    }

    glib::MainLoop::new(None, false).run();
    Ok(())
}

fn install_css(display: &gdk::Display) {
    let css = gtk::CssProvider::new();
    // Keep controls compact within the panel while inheriting the GTK theme.
    css.load_from_data(
        ".rail-panel button {
             min-width: 0;
             min-height: 0;
             padding: 3px 5px;
             border-radius: 4px;
         }
         .rail-panel button.rail-indicator {
             padding-left: 3px;
             padding-right: 3px;
         }
         .rail-panel .rail-tray > button {
             padding-left: 2px;
             padding-right: 2px;
         }",
    );
    gtk::style_context_add_provider_for_display(
        display,
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

impl Panel {
    fn sync_monitors(self: &Rc<Self>, monitors: &gtk::gio::ListModel) {
        let monitors = (0..monitors.n_items())
            .filter_map(|index| monitors.item(index).and_downcast::<gdk::Monitor>())
            .collect::<Vec<_>>();
        let mut bars = self.bars.borrow_mut();
        bars.retain(|bar| {
            if monitors.contains(&bar.monitor) {
                true
            } else {
                self.close_menu();
                bar.window.close();
                false
            }
        });
        let state = self.state.borrow();
        for monitor in monitors {
            if !bars.iter().any(|bar| bar.monitor == monitor) {
                let bar = Bar::new(self, monitor);
                bar.update_workspaces(self, &state);
                bar.update_indicators(&state);
                bar.update_tray(self, state.tray.as_ref());
                bar.window.present();
                bars.push(bar);
            }
        }
    }

    fn update(self: &Rc<Self>, message: Message) {
        let mut state = self.state.borrow_mut();
        let (workspaces, tray) = match message {
            Message::Workspaces(value) => {
                state.workspaces = value;
                (true, false)
            }
            Message::Tray(value) => {
                state.tray = value;
                (false, true)
            }
            Message::Audio(value) => {
                state.audio = value;
                (false, false)
            }
            Message::Metrics(value) => {
                state.metrics = Some(value);
                (false, false)
            }
            Message::Privacy(value) => {
                state.privacy = value;
                (false, false)
            }
            Message::Camera(value) => {
                state.camera = value;
                (false, false)
            }
            Message::Network(value) => {
                state.network = value;
                (false, false)
            }
            Message::Bluetooth(value) => {
                state.bluetooth = value;
                (false, false)
            }
        };

        for bar in self.bars.borrow().iter() {
            if workspaces {
                bar.update_workspaces(self, &state);
            } else if tray {
                bar.update_tray(self, state.tray.as_ref());
            } else {
                bar.update_indicators(&state);
            }
        }
    }

    fn scroll_workspace(&self, monitor: &gdk::Monitor, direction: f64) {
        let state = self.state.borrow();
        let workspaces = workspaces_for(monitor, &state);
        let Some(index) = workspaces.iter().position(|workspace| workspace.is_active) else {
            return;
        };
        let adjacent = if direction < 0.0 {
            index.checked_sub(1)
        } else {
            Some(index + 1)
        };
        if let Some(workspace) = adjacent.and_then(|index| workspaces.get(index)) {
            let _ = self.focus.try_send(workspace.id);
        }
    }

    fn close_menu(&self) {
        self.menu_generation
            .set(self.menu_generation.get().wrapping_add(1));
        let popup = self.menu.borrow_mut().take();
        if let Some(popup) = popup {
            popup.popdown();
            if popup.parent().is_some() {
                popup.unparent();
            }
        }
    }

    fn click_tray(self: &Rc<Self>, anchor: &gtk::Button, item: tray::Item, click: tray::Click) {
        let Ok(permit) = self.tray_requests.clone().try_acquire_owned() else {
            return;
        };
        self.close_menu();
        let Some(connection) = self
            .state
            .borrow()
            .tray
            .as_ref()
            .map(|tray| tray.connection.clone())
        else {
            return;
        };
        let generation = self.menu_generation.get();
        let worker = self.runtime.spawn(async move {
            let _permit = permit;
            tray::click(&connection, item, click).await
        });
        let panel = Rc::downgrade(self);
        let anchor = anchor.downgrade();
        glib::MainContext::default().spawn_local(async move {
            let result = report(worker).await;
            let (Some(panel), Some(anchor), Some(menu)) =
                (panel.upgrade(), anchor.upgrade(), result.flatten())
            else {
                return;
            };
            if panel.menu_generation.get() == generation && anchor.is_mapped() {
                panel.open_menu(&anchor, menu);
            }
        });
    }

    fn open_menu(self: &Rc<Self>, anchor: &gtk::Button, menu: tray::Menu) {
        let popup = gtk::Popover::builder()
            .position(gtk::PositionType::Bottom)
            .has_arrow(true)
            .autohide(true)
            .build();
        popup.set_parent(anchor);
        let weak = Rc::downgrade(self);
        popup.connect_closed(move |popup| {
            if let Some(panel) = weak.upgrade() {
                let is_active = panel.menu.borrow().as_ref() == Some(popup);
                if is_active {
                    panel.menu.borrow_mut().take();
                    panel
                        .menu_generation
                        .set(panel.menu_generation.get().wrapping_add(1));
                }
            }
            if popup.parent().is_some() {
                popup.unparent();
            }
        });
        self.populate_menu(&popup, menu);
        *self.menu.borrow_mut() = Some(popup.clone());
        popup.popup();
    }

    fn populate_menu(self: &Rc<Self>, popup: &gtk::Popover, menu: tray::Menu) {
        let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = label(&menu.title);
        title.set_hexpand(true);
        title.set_halign(gtk::Align::Start);
        heading.append(&title);
        if menu.parent != 0 {
            let back = flat_button("Back");
            let weak = Rc::downgrade(self);
            let parent = menu.clone();
            back.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.menu_at(parent.clone(), 0);
                }
            });
            heading.append(&back);
        }
        let close = flat_button("Close");
        let weak = Rc::downgrade(self);
        close.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.close_menu();
            }
        });
        heading.append(&close);
        body.append(&heading);
        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let entries = gtk::Box::new(gtk::Orientation::Vertical, 2);
        for entry in &menu.entries {
            let button = flat_button(&entry.label);
            button.set_sensitive(entry.enabled);
            let weak = Rc::downgrade(self);
            let parent = menu.clone();
            let id = entry.id;
            let submenu = entry.submenu;
            button.connect_clicked(move |_| {
                let Some(panel) = weak.upgrade() else { return };
                if submenu {
                    panel.menu_at(parent.clone(), id);
                } else {
                    let connection = panel
                        .state
                        .borrow()
                        .tray
                        .as_ref()
                        .map(|tray| tray.connection.clone());
                    panel.close_menu();
                    if let Some(connection) = connection
                        && let Ok(permit) = panel.tray_requests.clone().try_acquire_owned()
                    {
                        let parent = parent.clone();
                        panel.runtime.spawn(async move {
                            let _permit = permit;
                            if let Err(error) = tray::activate_entry(&connection, parent, id).await
                            {
                                eprintln!("rail: activate tray menu entry. {error:#}");
                            }
                        });
                    }
                }
            });
            entries.append(&button);
        }

        let scroller = gtk::ScrolledWindow::builder()
            .child(&entries)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(320)
            .propagate_natural_height(true)
            .build();
        body.set_size_request(270, -1);
        body.append(&scroller);
        popup.set_child(Some(&body));
    }

    fn menu_at(self: &Rc<Self>, menu: tray::Menu, id: i32) {
        let Ok(permit) = self.tray_requests.clone().try_acquire_owned() else {
            return;
        };
        let Some(connection) = self
            .state
            .borrow()
            .tray
            .as_ref()
            .map(|tray| tray.connection.clone())
        else {
            return;
        };
        let generation = self.menu_generation.get().wrapping_add(1);
        self.menu_generation.set(generation);
        let worker = self.runtime.spawn(async move {
            let _permit = permit;
            tray::menu_at(&connection, menu.item, menu.path, menu.title, id).await
        });
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let result = report(worker).await;
            if let (Some(panel), Some(menu)) = (weak.upgrade(), result)
                && panel.menu_generation.get() == generation
            {
                let popup = panel.menu.borrow().clone();
                if let Some(popup) = popup {
                    panel.populate_menu(&popup, menu);
                }
            }
        });
    }
}

impl Bar {
    fn new(panel: &Rc<Panel>, monitor: gdk::Monitor) -> Self {
        let window = gtk::Window::builder()
            .title("Rail")
            .decorated(false)
            .default_height(BAR_HEIGHT)
            .build();
        window.init_layer_shell();
        window.set_namespace(Some(NAME));
        window.set_layer(Layer::Top);
        window.set_monitor(Some(&monitor));
        window.set_keyboard_mode(KeyboardMode::None);
        window.auto_exclusive_zone_enable();
        for edge in [Edge::Top, Edge::Left, Edge::Right] {
            window.set_anchor(edge, true);
        }
        let workspaces = row(2);
        let weak = Rc::downgrade(panel);
        let output = monitor.clone();
        on_scroll(&workspaces, move |direction| {
            if let Some(panel) = weak.upgrade() {
                panel.scroll_workspace(&output, direction);
            }
        });
        let microphone = label("Mic");
        let sharing = label("Sharing");
        let camera = label("Camera");
        let privacy = row(8);
        for widget in [&microphone, &sharing, &camera] {
            privacy.append(widget);
        }
        let clock = label("");
        clock.set_single_line_mode(true);
        let clock_button = calendar_button(panel, &clock);

        let config = &panel.config;
        let cpu = Indicator::new(config, Module::Sysinfo, "CPU", "rail-cpu-symbolic");
        let memory = Indicator::new(config, Module::Sysinfo, "RAM", "rail-memory-symbolic");
        let sysinfo = row(2);
        sysinfo.append(&cpu.widget);
        sysinfo.append(&memory.widget);
        let volume = Indicator::new(config, Module::Volume, "Volume", "rail-volume-symbolic");
        let audio = panel.adjust_audio.clone();
        on_button(&volume.widget, 3, move || {
            let _ = audio.try_send(AudioAction::Mute);
        });
        let audio = panel.adjust_audio.clone();
        on_scroll(&volume.widget, move |direction| {
            let _ = audio.try_send(if direction < 0.0 {
                AudioAction::Raise
            } else {
                AudioAction::Lower
            });
        });
        let network = Indicator::new(config, Module::Network, "Network", "rail-network-symbolic");
        let bluetooth = Indicator::new(
            config,
            Module::Bluetooth,
            "Bluetooth",
            "rail-bluetooth-symbolic",
        );
        let tray = row(1);
        tray.add_css_class("rail-tray");
        let session = Indicator::new(config, Module::Session, "Session", "rail-session-symbolic");

        let section = |entries: &[Entry], spacing| {
            let section = row(spacing);
            for entry in entries {
                match entry {
                    Entry::Module(module) => {
                        let widget: &gtk::Widget = match module {
                            Module::Workspaces => workspaces.upcast_ref(),
                            Module::Privacy => privacy.upcast_ref(),
                            Module::Clock => clock_button.upcast_ref(),
                            Module::Sysinfo => sysinfo.upcast_ref(),
                            Module::Volume => &volume.widget,
                            Module::Network => &network.widget,
                            Module::Bluetooth => &bluetooth.widget,
                            Module::Systray => tray.upcast_ref(),
                            Module::Session => &session.widget,
                        };
                        section.append(widget);
                    }
                    Entry::Text(value) => {
                        let text = label(value);
                        text.set_single_line_mode(true);
                        section.append(&text);
                    }
                    Entry::Separator => {
                        if let Some(value) = &config.separator {
                            let text = label(value);
                            text.set_single_line_mode(true);
                            section.append(&text);
                        } else {
                            section.append(&gtk::Separator::new(gtk::Orientation::Vertical));
                        }
                    }
                }
            }
            section
        };
        let layout = gtk::CenterBox::builder()
            .start_widget(&section(&config.layout.left, 4))
            .center_widget(&section(&config.layout.middle, 8))
            .end_widget(&section(&config.layout.right, 3))
            .margin_start(9)
            .margin_end(9)
            .build();
        layout.set_direction(gtk::TextDirection::Ltr);
        layout.add_css_class("rail-panel");
        window.set_child(Some(&layout));

        let bar = Self {
            monitor,
            window,
            workspaces,
            privacy,
            microphone,
            sharing,
            camera,
            clock,
            cpu,
            memory,
            volume,
            network,
            bluetooth,
            tray,
            tray_items: RefCell::default(),
        };
        bar.update_clock(&panel.config.clock_format);
        bar
    }

    fn update_workspaces(&self, panel: &Panel, state: &State) {
        empty(&self.workspaces);
        for workspace in workspaces_for(&self.monitor, state) {
            let label = panel.config.workspaces.label(
                workspace.idx,
                workspace.name.as_deref(),
                workspace.is_active,
            );
            let text = gtk::Label::new(Some(&label));
            text.set_single_line_mode(true);
            let button = gtk::Button::builder().child(&text).build();
            let identity = match workspace.name.as_deref().filter(|name| !name.is_empty()) {
                Some(name) => format!("Workspace {}: {name}", workspace.idx),
                None => format!("Workspace {}", workspace.idx),
            };
            let hint = if workspace.is_urgent {
                format!("{identity} (urgent)")
            } else {
                identity
            };
            button.set_tooltip_text(Some(&hint));
            button.update_property(&[gtk::accessible::Property::Label(&hint)]);
            if !workspace.is_active {
                button.add_css_class("flat");
            }
            if workspace.is_urgent {
                button.add_css_class("error");
            }
            let id = workspace.id;
            let focus = panel.focus.clone();
            button.connect_clicked(move |_| {
                let _ = focus.try_send(id);
            });
            self.workspaces.append(&button);
        }
    }

    fn update_clock(&self, format: &str) {
        let time = Local::now();
        self.clock.set_label(&time.format(format).to_string());
    }

    fn update_indicators(&self, state: &State) {
        let privacy = state.privacy.as_ref();
        let mic = privacy.filter(|value| !value.microphone.is_empty());
        self.microphone.set_visible(mic.is_some());
        if let Some(value) = mic {
            self.microphone.set_tooltip_text(Some(&format!(
                "Microphone in use\n{}",
                value.microphone.join("\n")
            )));
        }
        let screen = privacy.filter(|value| !value.screen.is_empty());
        self.sharing.set_visible(screen.is_some());
        self.privacy
            .set_visible(mic.is_some() || screen.is_some() || state.camera.is_some());
        if let Some(value) = screen {
            self.sharing.set_tooltip_text(Some(&format!(
                "Screen sharing or video capture\n{}",
                value.screen.join("\n")
            )));
        }
        self.camera.set_visible(state.camera.is_some());
        if let Some(camera) = &state.camera {
            self.camera.set_label(if camera.unavailable {
                "Camera ?"
            } else {
                "Camera"
            });
            self.camera.set_tooltip_text(Some(&camera.details));
        }
        let cpu = state.metrics.as_ref().and_then(|metrics| metrics.cpu);
        let cpu = percentage(cpu);
        self.cpu
            .update(&format!("CPU {cpu}"), &cpu, "rail-cpu-symbolic", None);
        let memory = state.metrics.as_ref().and_then(|metrics| metrics.memory);
        let memory_usage = percentage(memory.map(|(percent, _, _)| percent));
        let memory_hint = memory.map_or_else(
            || "Memory data unavailable".into(),
            |(_, used, total)| {
                format!(
                    "{:.1} / {:.1} GiB in use",
                    used as f64 / 1_048_576.0,
                    total as f64 / 1_048_576.0
                )
            },
        );
        self.memory.update(
            &format!("RAM {memory_usage}"),
            &memory_usage,
            "rail-memory-symbolic",
            Some(&memory_hint),
        );

        if state.audio.is_some_and(|audio| audio.muted) {
            self.volume
                .update("Muted", "", "rail-volume-muted-symbolic", None);
        } else {
            let volume = percentage(state.audio.map(|audio| audio.level));
            self.volume.update(
                &format!("Vol {volume}"),
                &volume,
                "rail-volume-symbolic",
                None,
            );
        }
        self.update_network(state.network.as_ref());
        self.update_bluetooth(state.bluetooth.as_ref());
    }

    fn update_network(&self, network: Option<&Network>) {
        let details = Some(network.map_or("Network data unavailable", |network| &network.details));
        match network.map(|network| network.link) {
            Some(NetworkLink::Wifi(Some(signal))) => {
                let signal = format!("{signal}%");
                self.network.update(
                    &format!("Wi-Fi {signal}"),
                    &signal,
                    "rail-wifi-symbolic",
                    details,
                );
            }
            Some(NetworkLink::Wifi(None)) => {
                self.network
                    .update("Wi-Fi", "", "rail-wifi-symbolic", details)
            }
            Some(NetworkLink::Ethernet) => {
                self.network
                    .update("Ethernet", "", "rail-ethernet-symbolic", details)
            }
            Some(NetworkLink::Offline) => {
                self.network
                    .update("Offline", "", "rail-network-offline-symbolic", details)
            }
            Some(NetworkLink::Other) => {
                self.network
                    .update("Network", "", "rail-network-symbolic", details)
            }
            None => self
                .network
                .update("Network —", "—", "rail-network-offline-symbolic", details),
        }
    }

    fn update_bluetooth(&self, bluetooth: Option<&Bluetooth>) {
        let details =
            Some(bluetooth.map_or("Bluetooth data unavailable", |bluetooth| &bluetooth.details));
        match bluetooth.map(|bluetooth| bluetooth.status) {
            Some(BluetoothStatus::On(0)) => {
                self.bluetooth
                    .update("Bluetooth", "", "rail-bluetooth-symbolic", details)
            }
            Some(BluetoothStatus::On(count)) => {
                let count = count.to_string();
                self.bluetooth.update(
                    &format!("Bluetooth {count}"),
                    &count,
                    "rail-bluetooth-symbolic",
                    details,
                );
            }
            Some(BluetoothStatus::Off) => {
                self.bluetooth
                    .update("Bluetooth off", "", "rail-bluetooth-off-symbolic", details)
            }
            Some(BluetoothStatus::NoAdapter) | None => {
                self.bluetooth
                    .update("Bluetooth —", "—", "rail-bluetooth-off-symbolic", details)
            }
        }
    }

    fn update_tray(&self, panel: &Rc<Panel>, tray: Option<&tray::Tray>) {
        let items = tray.map_or(&[][..], |tray| tray.items.as_slice());
        if *self.tray_items.borrow() == items {
            return;
        }
        panel.close_menu();
        empty(&self.tray);
        let icon_theme = gtk::IconTheme::for_display(&self.tray.display());
        for item in items {
            let button = flat_button("");
            button.set_size_request(24, 28);
            button.set_tooltip_text(Some(&item.label));
            button.update_property(&[gtk::accessible::Property::Label(&item.label)]);
            if let Some(name) = item
                .themed_icon
                .as_deref()
                .filter(|name| icon_theme.has_icon(name))
            {
                let image = gtk::Image::from_icon_name(name);
                image.set_pixel_size(18);
                button.set_child(Some(&image));
            } else if let Some(icon) = &item.icon {
                let bytes = glib::Bytes::from_owned(icon.rgba.clone());
                let format = if icon.premultiplied {
                    gdk::MemoryFormat::R8g8b8a8Premultiplied
                } else {
                    gdk::MemoryFormat::R8g8b8a8
                };
                let texture = gdk::MemoryTexture::new(
                    icon.width,
                    icon.height,
                    format,
                    &bytes,
                    icon.width as usize * 4,
                );
                let image = gtk::Image::from_paintable(Some(&texture));
                image.set_pixel_size(18);
                button.set_child(Some(&image));
            } else {
                button.set_label(
                    &item
                        .label
                        .chars()
                        .next()
                        .unwrap_or('•')
                        .to_uppercase()
                        .to_string(),
                );
            }
            let weak = Rc::downgrade(panel);
            let primary = item.clone();
            button.connect_clicked(move |button| {
                if let Some(panel) = weak.upgrade() {
                    panel.click_tray(button, primary.clone(), tray::Click::Primary);
                }
            });
            for (number, click) in [(2, tray::Click::Secondary), (3, tray::Click::Context)] {
                let weak = Rc::downgrade(panel);
                let anchor = button.downgrade();
                let item = item.clone();
                on_button(&button, number, move || {
                    if let (Some(panel), Some(anchor)) = (weak.upgrade(), anchor.upgrade()) {
                        panel.click_tray(&anchor, item.clone(), click);
                    }
                });
            }
            self.tray.append(&button);
        }
        *self.tray_items.borrow_mut() = items.to_vec();
    }
}

fn workspaces_for<'a>(monitor: &gdk::Monitor, state: &'a State) -> Vec<&'a Workspace> {
    let Some(workspaces) = &state.workspaces else {
        return Vec::new();
    };
    let connector = monitor.connector();
    let output = connector.as_deref().or_else(|| {
        workspaces
            .iter()
            .find(|workspace| workspace.is_focused)?
            .output
            .as_deref()
    });
    let mut filtered = workspaces
        .iter()
        .filter(|workspace| workspace.output.as_deref() == output)
        .collect::<Vec<_>>();
    filtered.sort_by_key(|workspace| workspace.idx);
    filtered
}

fn row(spacing: i32) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
    row.set_valign(gtk::Align::Center);
    row
}

fn label(value: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(value));
    label.set_ellipsize(pango::EllipsizeMode::End);
    label
}

fn flat_button(value: &str) -> gtk::Button {
    let button = gtk::Button::with_label(value);
    button.add_css_class("flat");
    button
}

fn calendar_button(panel: &Rc<Panel>, clock: &gtk::Label) -> gtk::MenuButton {
    let calendar = gtk::Calendar::new();
    calendar.connect_map(|calendar| {
        if let Ok(today) = glib::DateTime::now_local() {
            calendar.select_day(&today);
        }
    });
    let popup = gtk::Popover::builder()
        .position(gtk::PositionType::Bottom)
        .autohide(true)
        .child(&calendar)
        .build();
    let weak = Rc::downgrade(panel);
    popup.connect_map(move |_| {
        if let Some(panel) = weak.upgrade() {
            panel.close_menu();
        }
    });
    gtk::MenuButton::builder()
        .child(clock)
        .direction(gtk::ArrowType::Down)
        .has_frame(false)
        .popover(&popup)
        .build()
}

struct Indicator {
    widget: gtk::Widget,
    text: gtk::Label,
    icon: Option<gtk::Image>,
}

impl Indicator {
    fn new(config: &Config, module: Module, name: &str, icon_name: &str) -> Self {
        let content = row(4);
        let icon = config.icons_for(module).then(|| {
            let icon = gtk::Image::from_icon_name(icon_name);
            icon.set_pixel_size(16);
            content.append(&icon);
            icon
        });
        let text = label(name);
        content.append(&text);

        let action = match config.on_click(module) {
            Some(ClickAction::Command(argv)) => Some(Launch::Command(argv.clone())),
            Some(ClickAction::Disabled) => None,
            None => match module {
                Module::Sysinfo => Some(Launch::Monitor),
                Module::Volume => Some(Launch::Mixer),
                Module::Session => Some(Launch::Session),
                _ => None,
            },
        };
        let widget = if let Some(action) = action {
            let button = gtk::Button::builder().child(&content).build();
            button.add_css_class("flat");
            button.add_css_class("rail-indicator");
            let name = name.to_owned();
            button.connect_clicked(move |_| {
                if let Err(error) = action.run() {
                    eprintln!("rail: open {name}. {error}");
                }
            });
            button.upcast()
        } else {
            content.upcast()
        };
        let indicator = Self { widget, text, icon };
        indicator.update(name, "", icon_name, None);
        indicator
    }

    fn update(&self, text: &str, compact: &str, icon_name: &str, details: Option<&str>) {
        let visible = if let Some(icon) = &self.icon {
            if icon.icon_name().as_deref() != Some(icon_name) {
                icon.set_icon_name(Some(icon_name));
            }
            compact
        } else {
            text
        };
        self.text.set_text(visible);
        self.text.set_visible(!visible.is_empty());
        self.widget.set_tooltip_text(details.or(Some(text)));
        self.widget
            .update_property(&[gtk::accessible::Property::Label(text)]);
    }
}

fn percentage(percent: Option<impl std::fmt::Display>) -> String {
    percent.map_or_else(|| "—".into(), |percent| format!("{percent}%"))
}

fn on_button(widget: &impl IsA<gtk::Widget>, button: u32, action: impl Fn() + 'static) {
    let gesture = gtk::GestureClick::new();
    gesture.set_button(button);
    gesture.connect_released(move |_, _, _, _| action());
    widget.add_controller(gesture);
}

fn on_scroll(widget: &impl IsA<gtk::Widget>, action: impl Fn(f64) + 'static) {
    let scroll = gtk::EventControllerScroll::new(
        gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::DISCRETE,
    );
    scroll.connect_scroll(move |_, dx, dy| {
        let direction = if dy == 0.0 { dx } else { dy };
        if direction == 0.0 {
            return glib::Propagation::Proceed;
        }
        action(direction);
        glib::Propagation::Stop
    });
    widget.add_controller(scroll);
}

fn empty(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

async fn report<T>(task: tokio::task::JoinHandle<Result<T>>) -> Option<T> {
    match task.await {
        Ok(Ok(value)) => Some(value),
        Ok(Err(error)) => {
            eprintln!("rail: tray operation. {error:#}");
            None
        }
        Err(error) => {
            eprintln!("rail: tray worker. {error}");
            None
        }
    }
}
