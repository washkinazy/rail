#![forbid(unsafe_code)]

mod backend;
mod tray;

use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    env,
    fs::{File, OpenOptions},
    hash::{Hash, Hasher},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use backend::{Audio, AudioAction, Camera, Launch, Metrics, Network, Privacy};
use chrono::{Datelike, Local, NaiveDate, Weekday};
use iced::{
    Alignment, Color, Element, Fill, Font, Subscription, Task, Theme, color, mouse,
    widget::{button, column, container, image, mouse_area, row, scrollable, space, svg, text},
    window,
};
use iced_exwlshell::{
    reexport::{
        Anchor, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings,
        OutputOption,
    },
    settings::{ExWlSettings, LayerShellSettings, StartMode},
    shell::{self, ExWlOutputInfo, ShellEvent},
    to_exwlshell_message,
};
use niri_ipc::Workspace;
use tokio::sync::Mutex;

const BAR_HEIGHT: u32 = 34;
const NAME: &str = "vantage";
const BACKGROUND: Color = color!(0x161e2a);
const FOREGROUND: Color = color!(0xe1e8f3);
const MUTED: Color = color!(0x9ba9bb);
const ACCENT: Color = color!(0x93ded1);
const ALERT: Color = color!(0xffbe83);

#[to_exwlshell_message]
#[derive(Clone, Debug)]
enum Message {
    Tick,
    Shell(ShellEvent),
    Workspaces(Option<Vec<Workspace>>),
    Audio(Option<Audio>),
    AudioResult(Result<Option<Audio>, String>),
    Adjust(AudioAction),
    VolumeScroll(mouse::ScrollDelta),
    Metrics(Metrics),
    Privacy(Option<Privacy>),
    Camera(Option<Camera>),
    Network(Option<Network>),
    Tray(Option<tray::Tray>),
    Focus(u64),
    WorkspaceScroll(window::Id, bool),
    Launch(Launch),
    ActionResult(Result<(), String>),
    Hover(window::Id, Option<String>),
    ShowHint(window::Id, u64, String),
    TrayClick(window::Id, tray::Item, tray::Click),
    MenuResult(window::Id, Result<Option<tray::Menu>, String>),
    MenuEntry(tray::Entry),
    MenuBack,
    CloseOverlay,
}

enum OverlayContent {
    Hint(String),
    Menu(tray::Menu),
}

struct Overlay {
    id: window::Id,
    parent: window::Id,
    content: OverlayContent,
}

struct Panel {
    shell_events: shell::ShellReceiver,
    outputs: HashMap<window::Id, ExWlOutputInfo>,
    workspaces: Option<Vec<Workspace>>,
    audio: Option<Audio>,
    audio_lock: Arc<Mutex<()>>,
    scroll_pixels: f32,
    metrics: Option<Metrics>,
    camera: Option<Camera>,
    network: Option<Network>,
    privacy: Option<Privacy>,
    tray: Option<tray::Tray>,
    time: chrono::DateTime<Local>,
    hover: u64,
    overlay: Option<Overlay>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("vantage: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => {}
        [arg] if arg == "daemon" => {}
        [arg] if arg == "--help" || arg == "-h" => {
            println!("Usage: vantage [daemon]\nRuns the Vantage panel until stopped.");
            return Ok(());
        }
        [arg] if arg == "--version" || arg == "-V" => {
            println!("vantage {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => bail!("usage: vantage [daemon]"),
    }
    let _instance = claim()?;
    iced_exwlshell::disable_clipboard();
    let (shell_sender, shell_receiver) = shell::channel();
    iced_exwlshell::daemon(
        move || Panel::new(shell_receiver.clone()),
        || NAME.to_owned(),
        Panel::update,
        Panel::view,
    )
    .theme(|_: &Panel, _| Theme::Dark)
    .style(|_, _| iced::theme::Style {
        background_color: BACKGROUND,
        text_color: FOREGROUND,
    })
    .subscription(Panel::subscription)
    .wl_settings(ExWlSettings {
        shell_broadcast: shell_sender,
        layer_settings: LayerShellSettings {
            anchor: Anchor::Bottom | Anchor::Left | Anchor::Right,
            layer: Layer::Top,
            size: LayerSize::fill_width(BAR_HEIGHT),
            exclusive_zone: BAR_HEIGHT as i32,
            keyboard_interactivity: KeyboardInteractivity::None,
            start_mode: StartMode::AllScreens,
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
    .context("run the panel")?;
    Ok(())
}

fn claim() -> Result<File> {
    let runtime =
        PathBuf::from(env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is unset")?);
    let metadata = runtime.metadata()?;
    ensure!(
        runtime.is_absolute() && metadata.is_dir() && metadata.mode() & 0o077 == 0,
        "Vantage needs a private XDG_RUNTIME_DIR"
    );
    let display = env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    let mut hash = DefaultHasher::new();
    runtime.join(display).hash(&mut hash);
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(runtime.join(format!("vantage-{:016x}.lock", hash.finish())))?;
    lock.try_lock()
        .context("another Vantage instance is using this display")?;
    Ok(lock)
}

impl Panel {
    fn new(shell_events: shell::ShellReceiver) -> Self {
        Self {
            shell_events,
            outputs: HashMap::new(),
            workspaces: None,
            audio: None,
            audio_lock: Arc::default(),
            scroll_pixels: 0.0,
            metrics: None,
            camera: None,
            network: None,
            privacy: None,
            tray: None,
            time: Local::now(),
            hover: 0,
            overlay: None,
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            self.shell_events.listen().map(Message::Shell),
            backend::subscriptions(),
            tray::subscription(),
            iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick),
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => self.time = Local::now(),
            Message::Shell(ShellEvent::WindowOutputChanged {
                window,
                output: Some(output),
            }) => {
                self.outputs.insert(window, output);
            }
            Message::Shell(ShellEvent::Closed(window)) => {
                self.outputs.remove(&window);
                if self
                    .overlay
                    .as_ref()
                    .is_some_and(|overlay| overlay.id == window)
                {
                    self.overlay = None;
                } else if self
                    .overlay
                    .as_ref()
                    .is_some_and(|overlay| overlay.parent == window)
                {
                    return self.close_overlay();
                }
            }
            Message::Shell(_) => {}
            Message::Workspaces(workspaces) => self.workspaces = workspaces,
            Message::Audio(audio) | Message::AudioResult(Ok(audio)) => self.audio = audio,
            Message::AudioResult(Err(error))
            | Message::ActionResult(Err(error))
            | Message::MenuResult(_, Err(error)) => eprintln!("vantage: {error}"),
            Message::ActionResult(Ok(())) => {}
            Message::Adjust(action) => return self.adjust_audio(action),
            Message::VolumeScroll(delta) => {
                let direction = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => y,
                    mouse::ScrollDelta::Pixels { y, .. } => {
                        self.scroll_pixels += y;
                        if self.scroll_pixels.abs() < 24.0 {
                            return Task::none();
                        }
                        std::mem::take(&mut self.scroll_pixels)
                    }
                };
                if direction != 0.0 {
                    return self.adjust_audio(if direction > 0.0 {
                        AudioAction::Raise
                    } else {
                        AudioAction::Lower
                    });
                }
            }
            Message::Metrics(metrics) => self.metrics = Some(metrics),
            Message::Privacy(privacy) => self.privacy = privacy,
            Message::Camera(camera) => self.camera = camera,
            Message::Network(network) => self.network = network,
            Message::Tray(tray) => self.tray = tray,
            Message::Focus(id) => return focus(id),
            Message::WorkspaceScroll(window, previous) => {
                let workspaces = self.relevant_workspaces(window);
                if let Some(index) = workspaces.iter().position(|workspace| workspace.is_active) {
                    let adjacent = if previous {
                        index.checked_sub(1)
                    } else {
                        Some(index + 1)
                    };
                    if let Some(workspace) = adjacent.and_then(|index| workspaces.get(index)) {
                        return focus(workspace.id);
                    }
                }
            }
            Message::Launch(action) => {
                if let Err(error) = action.run() {
                    eprintln!("vantage: open {action:?}. {error}");
                }
            }
            Message::Hover(parent, label) => {
                self.hover = self.hover.wrapping_add(1);
                if self
                    .overlay
                    .as_ref()
                    .is_some_and(|overlay| matches!(overlay.content, OverlayContent::Menu(_)))
                {
                    return Task::none();
                }
                let close = self.close_overlay();
                if let Some(label) = label {
                    let sequence = self.hover;
                    let delay = Task::perform(
                        async move {
                            tokio::time::sleep(Duration::from_millis(420)).await;
                            label
                        },
                        move |label| Message::ShowHint(parent, sequence, label),
                    );
                    return Task::batch([close, delay]);
                }
                return close;
            }
            Message::ShowHint(parent, sequence, label) if sequence == self.hover => {
                if self.overlay.is_none() && self.outputs.contains_key(&parent) {
                    return self.open_overlay(parent, OverlayContent::Hint(label));
                }
            }
            Message::ShowHint(..) => {}
            Message::TrayClick(parent, item, click) => {
                self.hover = self.hover.wrapping_add(1);
                let close = self.close_overlay();
                if let Some(tray) = &self.tray {
                    let connection = tray.connection.clone();
                    let request = Task::perform(
                        async move { tray::click(&connection, item, click).await },
                        move |result| {
                            Message::MenuResult(
                                parent,
                                result.map_err(|error| format!("{error:#}")),
                            )
                        },
                    );
                    return Task::batch([close, request]);
                }
                return close;
            }
            Message::MenuResult(parent, Ok(Some(menu))) => {
                return self.open_overlay(parent, OverlayContent::Menu(menu));
            }
            Message::MenuResult(_, Ok(None)) => {}
            Message::MenuEntry(entry) => {
                if let (
                    Some(Overlay {
                        parent,
                        content: OverlayContent::Menu(menu),
                        ..
                    }),
                    Some(tray),
                ) = (&self.overlay, &self.tray)
                {
                    if entry.submenu {
                        return menu_at(tray, *parent, menu, entry.id);
                    }
                    let connection = tray.connection.clone();
                    let menu = menu.clone();
                    let action = Task::perform(
                        async move { tray::activate_entry(&connection, menu, entry.id).await },
                        |result| {
                            Message::ActionResult(result.map_err(|error| format!("{error:#}")))
                        },
                    );
                    return Task::batch([self.close_overlay(), action]);
                }
            }
            Message::MenuBack => {
                if let (
                    Some(Overlay {
                        parent,
                        content: OverlayContent::Menu(menu),
                        ..
                    }),
                    Some(tray),
                ) = (&self.overlay, &self.tray)
                {
                    return menu_at(tray, *parent, menu, 0);
                }
            }
            Message::CloseOverlay => return self.close_overlay(),
            _ => {}
        }
        Task::none()
    }

    fn adjust_audio(&self, action: AudioAction) -> Task<Message> {
        Task::perform(
            backend::change_audio(self.audio_lock.clone(), action),
            |result| Message::AudioResult(result.map_err(|error| format!("{error:#}"))),
        )
    }

    fn close_overlay(&mut self) -> Task<Message> {
        self.overlay
            .take()
            .map_or_else(Task::none, |overlay| window::close(overlay.id))
    }

    fn open_overlay(&mut self, parent: window::Id, content: OverlayContent) -> Task<Message> {
        let output_option = self
            .outputs
            .get(&parent)
            .map_or(OutputOption::Active, |output| {
                OutputOption::GlobalName(output.id)
            });
        let id = window::Id::unique();
        let (width, height, menu) = match &content {
            OverlayContent::Hint(text) => {
                let longest = text
                    .lines()
                    .map(|line| line.chars().count())
                    .max()
                    .unwrap_or(18);
                (
                    (longest as u32 * 8 + 28).clamp(150, 380),
                    (text.lines().count() as u32 * 18 + 22).clamp(44, 240),
                    false,
                )
            }
            OverlayContent::Menu(menu) => (
                288,
                (menu.entries.len() as u32 * 29 + 45).clamp(90, 400),
                true,
            ),
        };
        let close = self.close_overlay();
        self.overlay = Some(Overlay {
            id,
            parent,
            content,
        });
        let create = Task::done(Message::NewLayerShell {
            id,
            settings: NewLayerShellSettings {
                anchor: if menu {
                    Anchor::Bottom | Anchor::Right
                } else {
                    Anchor::Bottom
                },
                layer: Layer::Overlay,
                size: LayerSize::px(width, height),
                exclusive_zone: Some(-1),
                margin: Some(Margin {
                    bottom: BAR_HEIGHT as i32 + 6,
                    right: if menu { 10 } else { 0 },
                    ..Default::default()
                }),
                keyboard_interactivity: KeyboardInteractivity::None,
                output_option,
                events_transparent: !menu,
                ..Default::default()
            },
        });
        Task::batch([close, create])
    }

    fn relevant_workspaces(&self, window: window::Id) -> Vec<&Workspace> {
        let mut list = Vec::new();
        if let Some(workspaces) = &self.workspaces {
            let active_output = self
                .outputs
                .get(&window)
                .and_then(|output| output.name.as_deref())
                .or_else(|| {
                    workspaces
                        .iter()
                        .find(|workspace| workspace.is_focused)
                        .and_then(|workspace| workspace.output.as_deref())
                });
            list.extend(
                workspaces
                    .iter()
                    .filter(|workspace| workspace.output.as_deref() == active_output),
            );
            list.sort_by_key(|workspace| workspace.idx);
        }
        list
    }

    fn view(&self, window: window::Id) -> Element<'_, Message> {
        if let Some(overlay) = &self.overlay
            && overlay.id == window
        {
            return overlay_view(&overlay.content);
        }
        let workspaces = self.relevant_workspaces(window);
        let workspace_row = row(workspaces.into_iter().map(|workspace| {
            let text_label = workspace.name.as_deref().unwrap_or_default();
            let text_label = if text_label.is_empty() {
                workspace.idx.to_string()
            } else {
                text_label.chars().take(18).collect()
            };
            button(text(text_label).size(13).color(if workspace.is_urgent {
                ALERT
            } else {
                FOREGROUND
            }))
            .style(if workspace.is_active {
                button::secondary
            } else {
                button::text
            })
            .on_press(Message::Focus(workspace.id))
            .padding([3, 9])
            .into()
        }))
        .spacing(2)
        .align_y(Alignment::Center);
        let left = mouse_area(workspace_row)
            .on_scroll(move |delta| Message::WorkspaceScroll(window, wheel_up(delta)));
        let mut center = row![].align_y(Alignment::Center).spacing(5);
        if let Some(privacy) = &self.privacy {
            if !privacy.microphone.is_empty() {
                center = center.push(hint(
                    window,
                    chip("Mic", ACCENT),
                    format!("Microphone in use\n{}", privacy.microphone.join("\n")),
                ));
            }
            if !privacy.screen.is_empty() {
                center = center.push(hint(
                    window,
                    chip("Sharing", ACCENT),
                    format!(
                        "Screen sharing or video capture\n{}",
                        privacy.screen.join("\n")
                    ),
                ));
            }
        }
        if let Some(camera) = &self.camera {
            let label = if camera.unavailable {
                "Camera ?"
            } else {
                "Camera"
            };
            center = center.push(hint(window, chip(label, ALERT), camera.details.clone()));
        }
        center = center.push(hint(
            window,
            chip(self.time.format("%a %d %b  %H:%M").to_string(), FOREGROUND),
            calendar(self.time.date_naive()),
        ));

        let cpu = self
            .metrics
            .as_ref()
            .and_then(|metrics| metrics.cpu)
            .map_or_else(|| "CPU —".into(), |cpu| format!("CPU {cpu}%"));
        let memory = self.metrics.as_ref().and_then(|metrics| metrics.memory);
        let memory_label = memory.map_or_else(
            || "RAM —".into(),
            |(percent, _, _)| format!("RAM {percent}%"),
        );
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
        let volume = self.audio.map_or_else(
            || "Vol —".into(),
            |audio| {
                if audio.muted {
                    "Muted".into()
                } else {
                    format!("Vol {}%", audio.level)
                }
            },
        );
        let network = self
            .network
            .as_ref()
            .map_or_else(|| "Network —".into(), |network| network.label.clone());
        let network_help = self.network.as_ref().map_or_else(
            || "Network data unavailable".into(),
            |network| network.details.clone(),
        );

        let cpu = mouse_area(chip(cpu, FOREGROUND)).on_press(Message::Launch(Launch::Monitor));
        let memory = mouse_area(hint(window, chip(memory_label, FOREGROUND), memory_hint))
            .on_press(Message::Launch(Launch::Monitor));
        let volume = mouse_area(chip(volume, FOREGROUND))
            .on_press(Message::Launch(Launch::Mixer))
            .on_right_press(Message::Adjust(AudioAction::Mute))
            .on_scroll(Message::VolumeScroll);
        let mut right = row![
            cpu,
            memory,
            volume,
            hint(window, chip(network, FOREGROUND), network_help)
        ]
        .spacing(2)
        .align_y(Alignment::Center);
        if let Some(tray) = &self.tray
            && !tray.items.is_empty()
        {
            right = right.push(chip("|", MUTED));
            for item in &tray.items {
                right = right.push(self.tray_item(window, item));
            }
        }
        right = right.push(chip("|", MUTED)).push(
            mouse_area(chip("Session", FOREGROUND)).on_press(Message::Launch(Launch::Session)),
        );

        container(
            row![
                left,
                space::horizontal(),
                center,
                space::horizontal(),
                right,
            ]
            .align_y(Alignment::Center)
            .spacing(6),
        )
        .padding([0, 9])
        .center_y(Fill)
        .width(Fill)
        .into()
    }

    fn tray_item(&self, window: window::Id, item: &tray::Item) -> Element<'_, Message> {
        let icon: Element<'_, Message> = match &item.icon {
            Some(tray::Icon::Bitmap(handle)) => image(handle.clone()).width(18).height(18).into(),
            Some(tray::Icon::Vector(handle)) => svg(handle.clone()).width(18).height(18).into(),
            None => text(
                item.label
                    .chars()
                    .next()
                    .unwrap_or('•')
                    .to_uppercase()
                    .to_string(),
            )
            .size(13)
            .into(),
        };
        hint(
            window,
            mouse_area(container(icon).center_x(24).center_y(28))
                .on_press(Message::TrayClick(
                    window,
                    item.clone(),
                    tray::Click::Primary,
                ))
                .on_middle_press(Message::TrayClick(
                    window,
                    item.clone(),
                    tray::Click::Secondary,
                ))
                .on_right_press(Message::TrayClick(
                    window,
                    item.clone(),
                    tray::Click::Context,
                )),
            item.label.clone(),
        )
        .into()
    }
}

fn chip(label: impl Into<String>, color: Color) -> Element<'static, Message> {
    container(
        text(label.into())
            .size(13)
            .color(color)
            .wrapping(text::Wrapping::None),
    )
    .padding([4, 5])
    .into()
}

fn hint<'a>(
    window: window::Id,
    content: impl Into<Element<'a, Message>>,
    label: String,
) -> iced::widget::MouseArea<'a, Message> {
    mouse_area(content)
        .on_enter(Message::Hover(window, Some(label)))
        .on_exit(Message::Hover(window, None))
}

fn wheel_up(delta: mouse::ScrollDelta) -> bool {
    match delta {
        mouse::ScrollDelta::Lines { x, y } | mouse::ScrollDelta::Pixels { x, y } => {
            if y == 0.0 {
                x > 0.0
            } else {
                y > 0.0
            }
        }
    }
}

fn focus(id: u64) -> Task<Message> {
    Task::perform(backend::focus(id), |result| {
        Message::ActionResult(result.map_err(|error| format!("{error:#}")))
    })
}

fn menu_at(tray: &tray::Tray, parent: window::Id, menu: &tray::Menu, id: i32) -> Task<Message> {
    let bus = tray.connection.clone();
    let menu = menu.clone();
    Task::perform(
        async move {
            tray::menu_at(&bus, menu.item, menu.path, menu.title, id)
                .await
                .map(Some)
        },
        move |result| Message::MenuResult(parent, result.map_err(|error| format!("{error:#}"))),
    )
}

fn overlay_view(content: &OverlayContent) -> Element<'_, Message> {
    match content {
        OverlayContent::Hint(label) => container(text(label).font(Font::MONOSPACE).size(13))
            .padding([9, 12])
            .center(Fill)
            .into(),
        OverlayContent::Menu(menu) => {
            let body = column(menu.entries.iter().map(|entry| {
                button(text(&entry.label).size(13))
                    .width(Fill)
                    .style(button::text)
                    .padding([5, 9])
                    .on_press_maybe(entry.enabled.then(|| Message::MenuEntry(entry.clone())))
                    .into()
            }))
            .spacing(2);
            let mut header = row![
                container(text(&menu.title).size(13).wrapping(text::Wrapping::None))
                    .clip(true)
                    .width(Fill),
            ]
            .spacing(6)
            .align_y(Alignment::Center);
            if menu.parent != 0 {
                header = header.push(button("Back").on_press(Message::MenuBack));
            }
            header = header.push(button("Close").on_press(Message::CloseOverlay));
            column![header, scrollable(body).height(Fill)]
                .padding(8)
                .spacing(5)
                .into()
        }
    }
}

fn calendar(today: NaiveDate) -> String {
    let first = today.with_day(1).unwrap_or(today);
    let mut date = first;
    let mut result = format!("{}\nMo  Tu  We  Th  Fr  Sa  Su\n", today.format("%B %Y"));
    for _ in 0..first.weekday().num_days_from_monday() {
        result.push_str("    ");
    }
    while date.month() == today.month() {
        if date == today {
            result.push_str(&format!("[{:>2}]", date.day()));
        } else {
            result.push_str(&format!(" {:>2} ", date.day()));
        }
        if date.weekday() == Weekday::Sun {
            result.push('\n');
        }
        let Some(next) = date.succ_opt() else { break };
        date = next;
    }
    result
}
