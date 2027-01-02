use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::Local;
use gtk::{gdk, gio, glib, pango, prelude::*};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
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
    workspaces::{self, Snapshot, Target},
};

const BAR_HEIGHT: i32 = 34;
const WORKSPACE_WIDTH: i32 = 30;
const NAME: &str = "rail";

#[derive(Default)]
struct State {
    workspaces: Option<Snapshot>,
    audio: Option<Audio>,
    metrics: Option<Metrics>,
    camera: Option<Camera>,
    network: Option<Network>,
    wifi_was_last_connected: bool,
    bluetooth: Option<Bluetooth>,
    privacy: Option<Privacy>,
    tray: Option<tray::Tray>,
}

struct Panel {
    config: Config,
    state: RefCell<State>,
    bars: RefCell<Vec<Bar>>,
    runtime: runtime::Handle,
    focus: Option<mpsc::Sender<Target>>,
    adjust_audio: mpsc::Sender<AudioAction>,
    menu_generation: Cell<u64>,
    tray_requests: Arc<Semaphore>,
    menu: RefCell<Option<Rc<TrayMenu>>>,
}

struct TrayMenu {
    widget: gtk::PopoverMenu,
    actions: gio::SimpleActionGroup,
    next_action: Cell<u64>,
}

struct TraySubmenu {
    model: gio::Menu,
    open: Cell<bool>,
    loading: Cell<bool>,
}

struct Bar {
    monitor: gdk::Monitor,
    window: gtk::Window,
    workspaces: gtk::Box,
    privacy: gtk::Box,
    microphone: gtk::Image,
    sharing: gtk::Image,
    camera: gtk::Image,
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
    let focus = layout
        .contains(Module::Workspaces)
        .then(|| workspaces::start(&runtime, send.clone()));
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
         .rail-panel button.rail-indicator,
         .rail-panel .rail-tray > button {
             padding-left: 3px;
             padding-right: 3px;
         }
         .rail-panel button.rail-workspace {
             padding-left: 2px;
             padding-right: 2px;
             border-left-width: 1px;
             border-right-width: 1px;
         }
         .rail-panel button.rail-workspace,
         .rail-panel button.rail-borderless,
         .rail-panel .rail-tray > button {
             outline: none;
             box-shadow: none;
         }
         .rail-panel button.rail-workspace:not(.flat) {
             border-color: alpha(currentColor, 0.16);
         }
         .rail-panel button.rail-workspace.flat,
         .rail-panel button.rail-borderless,
         .rail-panel .rail-tray > button {
             border-color: transparent;
         }
         .rail-panel button.rail-workspace label {
             font-feature-settings: \"tnum\" 1;
         }
         .rail-privacy-icon {
             padding: 2px 5px;
             border: 1px solid alpha(#d9a243, 0.52);
             border-radius: 4px;
             background-color: alpha(#d9a243, 0.17);
         }
         .rail-privacy-icon.unavailable {
             border-color: alpha(currentColor, 0.27);
             background-color: alpha(currentColor, 0.09);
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
                bar.update_indicators(&state);
                bar.update_tray(self, state.tray.as_ref());
                bar.window.present();
                bars.push(bar);
            }
        }
        for bar in bars.iter() {
            bar.update_workspaces(self, &state);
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
                match value.as_ref().map(|network| network.link) {
                    Some(NetworkLink::Wifi(_)) => state.wifi_was_last_connected = true,
                    Some(NetworkLink::Ethernet) => state.wifi_was_last_connected = false,
                    _ => {}
                }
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
        let workspaces = workspace_strip(monitor, &state);
        let Some(index) = workspaces.iter().position(|workspace| workspace.active) else {
            return;
        };
        let adjacent = if direction < 0.0 {
            index.checked_sub(1)
        } else {
            Some(index + 1)
        };
        if let Some(target) = adjacent.and_then(|index| workspaces.get(index)?.target)
            && let Some(focus) = &self.focus
        {
            let _ = focus.try_send(target);
        }
    }

    fn close_menu(&self) {
        self.menu_generation
            .set(self.menu_generation.get().wrapping_add(1));
        let popup = self.menu.borrow_mut().take();
        if let Some(popup) = popup {
            popup.widget.popdown();
            if popup.widget.parent().is_some() {
                popup.widget.unparent();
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
        let model = gio::Menu::new();
        let widget = gtk::PopoverMenu::from_model_full(&model, gtk::PopoverMenuFlags::NESTED);
        widget.set_position(gtk::PositionType::Bottom);
        widget.set_has_arrow(false);
        widget.set_autohide(true);
        widget.set_parent(anchor);
        if let Some(scroller) = widget.child().and_downcast::<gtk::ScrolledWindow>() {
            scroller.set_max_content_height(320);
        }
        let actions = gio::SimpleActionGroup::new();
        let unavailable = gio::SimpleAction::new("unavailable", None);
        unavailable.set_enabled(false);
        actions.add_action(&unavailable);
        widget.insert_action_group("tray", Some(&actions));
        let weak = Rc::downgrade(self);
        widget.connect_closed(move |widget| {
            let panel = weak.clone();
            let widget = widget.clone();
            // Leave the action group attached until GTK finishes dispatching the click.
            glib::idle_add_local_once(move || {
                if let Some(panel) = panel.upgrade() {
                    let is_active = panel
                        .menu
                        .borrow()
                        .as_ref()
                        .is_some_and(|popup| popup.widget == widget);
                    if is_active {
                        panel.menu.borrow_mut().take();
                        panel
                            .menu_generation
                            .set(panel.menu_generation.get().wrapping_add(1));
                    }
                }
                if widget.parent().is_some() {
                    widget.unparent();
                }
            });
        });
        let popup = Rc::new(TrayMenu {
            widget,
            actions,
            next_action: Cell::new(0),
        });
        self.populate_menu(&popup, &model, menu);
        *self.menu.borrow_mut() = Some(popup.clone());
        popup.widget.popup();
    }

    fn populate_menu(self: &Rc<Self>, popup: &Rc<TrayMenu>, model: &gio::Menu, menu: tray::Menu) {
        let menu = Rc::new(menu);
        let mut section = gio::Menu::new();
        for entry in &menu.entries {
            let tray::Entry::Item(entry) = entry else {
                if section.n_items() > 0 {
                    model.append_section(None, &section);
                    section = gio::Menu::new();
                }
                continue;
            };
            if popup.actions.list_actions().len() > 512 {
                break;
            }
            let index = popup.next_action.get();
            popup.next_action.set(index + 1);
            let name = format!("entry{index}");
            let detailed_name = format!("tray.{name}");
            let label = entry.label.replace('_', "__");
            let item = if entry.submenu {
                self.submenu_item(popup, &menu, entry, &label, &name, &detailed_name)
            } else {
                self.menu_action(popup, &menu, entry, &label, &name, &detailed_name)
            };
            section.append_item(&item);
        }
        if section.n_items() > 0 {
            model.append_section(None, &section);
        }
    }

    fn menu_action(
        self: &Rc<Self>,
        popup: &Rc<TrayMenu>,
        menu: &Rc<tray::Menu>,
        entry: &tray::MenuItem,
        label: &str,
        name: &str,
        detailed_name: &str,
    ) -> gio::MenuItem {
        let item = gio::MenuItem::new(Some(label), Some(detailed_name));
        let action = match entry.toggle {
            Some(tray::Toggle::Checkmark(checked)) => {
                gio::SimpleAction::new_stateful(name, None, &checked.to_variant())
            }
            Some(tray::Toggle::Radio(checked)) => {
                let state = if checked { "selected" } else { "unselected" };
                item.set_action_and_target_value(
                    Some(detailed_name),
                    Some(&"selected".to_variant()),
                );
                gio::SimpleAction::new_stateful(
                    name,
                    Some(glib::VariantTy::STRING),
                    &state.to_variant(),
                )
            }
            None => gio::SimpleAction::new(name, None),
        };
        action.set_enabled(entry.enabled);
        let panel = Rc::downgrade(self);
        let popup_weak = Rc::downgrade(popup);
        let menu = menu.clone();
        let id = entry.id;
        action.connect_activate(move |_, _| {
            let Some(panel) = panel.upgrade() else {
                return;
            };
            // GTK may dismiss the popover before it dispatches a plain action.
            panel.activate_menu_entry(&menu, id);
            let panel = Rc::downgrade(&panel);
            let popup = popup_weak.clone();
            glib::idle_add_local_once(move || {
                if let (Some(panel), Some(popup)) = (panel.upgrade(), popup.upgrade())
                    && panel.menu_is_open(&popup)
                {
                    panel.close_menu();
                }
            });
        });
        popup.actions.add_action(&action);
        item
    }

    fn submenu_item(
        self: &Rc<Self>,
        popup: &Rc<TrayMenu>,
        menu: &Rc<tray::Menu>,
        entry: &tray::MenuItem,
        label: &str,
        name: &str,
        detailed_name: &str,
    ) -> gio::MenuItem {
        let submenu = Rc::new(TraySubmenu {
            model: gio::Menu::new(),
            open: Cell::new(false),
            loading: Cell::new(false),
        });
        submenu
            .model
            .append(Some("Loading…"), Some("tray.unavailable"));
        let item = gio::MenuItem::new_submenu(Some(label), &submenu.model);
        if !entry.enabled || entry.id == menu.parent || entry.id == 0 {
            item.set_action_and_target_value(Some("tray.unavailable"), None);
            return item;
        }
        item.set_attribute_value("submenu-action", Some(&detailed_name.to_variant()));
        let action = gio::SimpleAction::new_stateful(name, None, &false.to_variant());
        let panel = Rc::downgrade(self);
        let popup_weak = Rc::downgrade(popup);
        let menu = menu.clone();
        let id = entry.id;
        action.connect_change_state(move |action, value| {
            let Some(open) = value.and_then(|value| value.get::<bool>()) else {
                return;
            };
            submenu.open.set(open);
            if !open {
                action.set_state(&false.to_variant());
                return;
            }
            let action = action.downgrade();
            let submenu = submenu.clone();
            let (panel, popup, menu) = (panel.clone(), popup_weak.clone(), menu.clone());
            glib::idle_add_local_once(move || {
                let (Some(panel), Some(popup), Some(action)) =
                    (panel.upgrade(), popup.upgrade(), action.upgrade())
                else {
                    return;
                };
                if submenu.open.get() && panel.menu_is_open(&popup) {
                    action.set_state(&true.to_variant());
                    if !submenu.loading.get() {
                        panel.load_submenu(&popup, submenu, action.downgrade(), &menu, id);
                    }
                }
            });
        });
        popup.actions.add_action(&action);
        item
    }

    fn menu_is_open(&self, popup: &Rc<TrayMenu>) -> bool {
        self.menu
            .borrow()
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(active, popup))
    }

    fn menu_connection(&self) -> Option<zbus::Connection> {
        self.state
            .borrow()
            .tray
            .as_ref()
            .map(|tray| tray.connection.clone())
    }

    fn activate_menu_entry(&self, menu: &tray::Menu, id: i32) {
        if let (Some(connection), Ok(permit)) = (
            self.menu_connection(),
            self.tray_requests.clone().try_acquire_owned(),
        ) {
            let menu = menu.clone();
            self.runtime.spawn(async move {
                let _permit = permit;
                if let Err(error) = tray::activate_entry(&connection, menu, id).await {
                    eprintln!("rail: activate tray menu entry. {error:#}");
                }
            });
        }
    }

    fn load_submenu(
        self: &Rc<Self>,
        popup: &Rc<TrayMenu>,
        submenu: Rc<TraySubmenu>,
        action: glib::WeakRef<gio::SimpleAction>,
        menu: &tray::Menu,
        id: i32,
    ) {
        let (Some(connection), Ok(permit)) = (
            self.menu_connection(),
            self.tray_requests.clone().try_acquire_owned(),
        ) else {
            submenu.show_unavailable(&popup.actions);
            return;
        };
        submenu.loading.set(true);
        submenu.clear(&popup.actions);
        submenu
            .model
            .append(Some("Loading…"), Some("tray.unavailable"));
        let item = menu.item.clone();
        let path = menu.path.clone();
        let worker = self.runtime.spawn(async move {
            let _permit = permit;
            tray::menu_at(&connection, item, path, id).await
        });
        let panel = Rc::downgrade(self);
        let popup = Rc::downgrade(popup);
        glib::MainContext::default().spawn_local(async move {
            let result = report(worker).await;
            let (Some(panel), Some(popup), Some(action)) =
                (panel.upgrade(), popup.upgrade(), action.upgrade())
            else {
                return;
            };
            submenu.loading.set(false);
            if !panel.menu_is_open(&popup)
                || popup
                    .actions
                    .lookup_action(action.name().as_str())
                    .is_none()
            {
                return;
            }
            let Some(menu) = result else {
                submenu.show_unavailable(&popup.actions);
                return;
            };
            submenu.model.remove_all();
            panel.populate_menu(&popup, &submenu.model, menu);
            if submenu.model.n_items() == 0 {
                submenu.append_unavailable();
            }
        });
    }
}

impl TraySubmenu {
    fn clear(&self, actions: &gio::SimpleActionGroup) {
        Self::remove_actions(self.model.upcast_ref(), actions);
        self.model.remove_all();
    }

    fn show_unavailable(&self, actions: &gio::SimpleActionGroup) {
        self.clear(actions);
        self.append_unavailable();
    }

    fn append_unavailable(&self) {
        self.model
            .append(Some("No actions available"), Some("tray.unavailable"));
    }

    fn remove_actions(model: &gio::MenuModel, actions: &gio::SimpleActionGroup) {
        for index in 0..model.n_items() {
            for attribute in ["action", "submenu-action"] {
                if let Some(value) = model.item_attribute_value(index, attribute, None)
                    && let Some(name) = value.str().and_then(|name| name.strip_prefix("tray."))
                    && name != "unavailable"
                {
                    actions.remove_action(name);
                }
            }
            for link in ["section", "submenu"] {
                if let Some(child) = model.item_link(index, link) {
                    Self::remove_actions(&child, actions);
                }
            }
        }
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
        workspaces.set_homogeneous(true);
        let weak = Rc::downgrade(panel);
        let output = monitor.clone();
        on_scroll(&workspaces, move |direction| {
            if let Some(panel) = weak.upgrade() {
                panel.scroll_workspace(&output, direction);
            }
        });
        let microphone = indicator_icon("rail-microphone-symbolic");
        let sharing = indicator_icon("rail-screen-share-symbolic");
        let camera = indicator_icon("rail-camera-symbolic");
        let privacy = row(4);
        for widget in [&microphone, &sharing, &camera] {
            widget.add_css_class("rail-privacy-icon");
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
        let network = Indicator::new(config, Module::Network, "Network", "rail-ethernet-symbolic");
        let bluetooth = Indicator::new(
            config,
            Module::Bluetooth,
            "Bluetooth",
            "rail-bluetooth-symbolic",
        );
        let tray = row(2);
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
        for workspace in workspace_strip(&self.monitor, state) {
            let value = panel.config.workspaces.label(
                workspace.index,
                workspace.name.as_deref(),
                workspace.active,
            );
            let text = label(&value);
            text.set_single_line_mode(true);
            // Keep long labels inside the button's requested width.
            text.set_max_width_chars(1);
            text.set_xalign(0.5);
            let button = gtk::Button::builder()
                .width_request(WORKSPACE_WIDTH)
                .focus_on_click(false)
                .child(&text)
                .build();
            button.add_css_class("rail-workspace");
            let identity = match workspace.name.as_deref().filter(|name| !name.is_empty()) {
                Some(name) => format!("Workspace {}: {name}", workspace.index),
                None => format!("Workspace {}", workspace.index),
            };
            let hint = if workspace.urgent {
                format!("{identity} (urgent)")
            } else {
                identity
            };
            let tooltip = panel
                .config
                .workspaces
                .custom_label(workspace.index)
                .filter(|label| Some(*label) != workspace.name.as_deref())
                .map(|label| format!("{hint}\n{label}"));
            button.set_tooltip_text(Some(tooltip.as_deref().unwrap_or(&hint)));
            button.update_property(&[gtk::accessible::Property::Label(&hint)]);
            if !workspace.active {
                button.add_css_class("flat");
            }
            if workspace.urgent {
                button.add_css_class("error");
            }
            if let (Some(target), Some(focus)) = (workspace.target, panel.focus.clone()) {
                button.connect_clicked(move |_| {
                    let _ = focus.try_send(target);
                });
            } else if !workspace.active {
                button.set_sensitive(false);
            }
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
            describe_privacy_icon(
                &self.microphone,
                "Microphone in use",
                &value.microphone.join("\n"),
            );
        }
        let screen = privacy.filter(|value| !value.screen.is_empty());
        self.sharing.set_visible(screen.is_some());
        self.privacy
            .set_visible(mic.is_some() || screen.is_some() || state.camera.is_some());
        if let Some(value) = screen {
            describe_privacy_icon(
                &self.sharing,
                "Screen sharing or video capture",
                &value.screen.join("\n"),
            );
        }
        self.camera.set_visible(state.camera.is_some());
        if let Some(camera) = &state.camera {
            let (icon, description) = if camera.unavailable {
                (
                    "rail-camera-unavailable-symbolic",
                    "Camera status unavailable",
                )
            } else {
                ("rail-camera-symbolic", "Camera in use")
            };
            if camera.unavailable {
                self.camera.add_css_class("unavailable");
            } else {
                self.camera.remove_css_class("unavailable");
            }
            self.camera.set_icon_name(Some(icon));
            describe_privacy_icon(&self.camera, description, &camera.details);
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
        self.update_network(state.network.as_ref(), state.wifi_was_last_connected);
        self.update_bluetooth(state.bluetooth.as_ref());
    }

    fn update_network(&self, network: Option<&Network>, wifi_was_last_connected: bool) {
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
                let icon = if wifi_was_last_connected {
                    "rail-wifi-offline-symbolic"
                } else {
                    "rail-ethernet-offline-symbolic"
                };
                self.network
                    .update_icon_only("Network offline", icon, details);
            }
            Some(NetworkLink::Other) => {
                let icon = if wifi_was_last_connected {
                    "rail-wifi-symbolic"
                } else {
                    "rail-ethernet-symbolic"
                };
                self.network.update("Network", "", icon, details)
            }
            None => {
                let icon = if wifi_was_last_connected {
                    "rail-wifi-unavailable-symbolic"
                } else {
                    "rail-ethernet-unavailable-symbolic"
                };
                self.network
                    .update_icon_only("Network status unavailable", icon, details);
            }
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

fn workspace_strip<'a>(monitor: &gdk::Monitor, state: &'a State) -> Vec<&'a workspaces::Workspace> {
    state.workspaces.as_ref().map_or_else(Vec::new, |snapshot| {
        snapshot.for_output(
            monitor.connector().as_deref(),
            monitor.display().monitors().n_items(),
        )
    })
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

fn indicator_icon(name: &str) -> gtk::Image {
    let icon = gtk::Image::from_icon_name(name);
    icon.set_pixel_size(16);
    icon
}

fn describe_privacy_icon(icon: &gtk::Image, description: &str, details: &str) {
    icon.update_property(&[gtk::accessible::Property::Label(description)]);
    icon.set_tooltip_text(Some(&format!("{description}\n{details}")));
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
    use_icons: bool,
}

impl Indicator {
    fn new(config: &Config, module: Module, name: &str, icon_name: &str) -> Self {
        let content = row(4);
        let use_icons = config.icons_for(module);
        let icon = (use_icons || module == Module::Network).then(|| {
            let icon = indicator_icon(icon_name);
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
            if matches!(module, Module::Sysinfo | Module::Session) {
                button.add_css_class("rail-borderless");
            }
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
        let indicator = Self {
            widget,
            text,
            icon,
            use_icons,
        };
        indicator.update(name, "", icon_name, None);
        indicator
    }

    fn update(&self, text: &str, compact: &str, icon_name: &str, details: Option<&str>) {
        self.render(text, compact, icon_name, details, self.use_icons);
    }

    fn update_icon_only(&self, text: &str, icon_name: &str, details: Option<&str>) {
        self.render(text, "", icon_name, details, true);
    }

    fn render(
        &self,
        text: &str,
        compact: &str,
        icon_name: &str,
        details: Option<&str>,
        show_icon: bool,
    ) {
        if let Some(icon) = &self.icon {
            if show_icon && icon.icon_name().as_deref() != Some(icon_name) {
                icon.set_icon_name(Some(icon_name));
            }
            icon.set_visible(show_icon);
        }
        let visible = if show_icon { compact } else { text };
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
