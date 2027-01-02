use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::File,
    future::poll_fn,
    io::{Cursor, Read},
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{
    sync::{Notify, Semaphore, mpsc::Sender, watch},
    task::JoinSet,
    time::{Instant, timeout, timeout_at},
};
use zbus::{
    Connection, MatchRule, MessageStream, OwnedVariant, Proxy,
    export::futures_core::Stream,
    fdo::{DBusProxy, RequestNameFlags},
    message::{Header, Type},
    names::BusName,
    object_server::SignalEmitter,
};

use crate::Message;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const MAX_ITEMS: usize = 128;
const MAX_ITEMS_PER_OWNER: usize = 8;
const MAX_HOSTS: usize = 64;
const MAX_PARALLEL_PROBES: usize = 16;
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const OWNER_LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);
// Leave room for every batch even if some item connections never reply.
const SCAN_TIMEOUT: Duration = Duration::from_secs(5);

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;
type Tooltip = (String, Pixmaps, String, String);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemId {
    name: String,
    path: String,
}

impl ItemId {
    fn parse(identifier: &str) -> Option<Self> {
        let (name, path) = identifier.split_once('/').map_or_else(
            || (identifier, "/StatusNotifierItem".to_owned()),
            |(name, path)| (name, format!("/{path}")),
        );
        BusName::try_from(name).ok()?;
        zbus::ObjectPath::try_from(path.as_str()).ok()?;
        Some(Self {
            name: name.to_owned(),
            path,
        })
    }

    fn identifier(&self) -> String {
        format!("{}{}", self.name, self.path)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Icon {
    pub width: i32,
    pub height: i32,
    pub rgba: Arc<[u8]>,
    pub premultiplied: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: ItemId,
    pub label: String,
    pub themed_icon: Option<String>,
    pub icon: Option<Icon>,
    pub is_menu: bool,
}

#[derive(Clone, Debug)]
pub struct Tray {
    pub connection: Connection,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug)]
pub struct Menu {
    pub item: ItemId,
    pub path: String,
    pub parent: i32,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Separator,
    Item(MenuItem),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub submenu: bool,
    pub toggle: Option<Toggle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Checkmark(bool),
    Radio(bool),
}

#[derive(Default)]
struct Watcher {
    // A declared service can disappear independently of the connection that registered it.
    items: BTreeMap<ItemId, String>,
    hosts: BTreeMap<String, String>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(
        &mut self,
        service: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = header
            .sender()
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("missing sender".into()))?
            .as_str();
        let identifier = if service.starts_with('/') {
            format!("{sender}{service}")
        } else {
            service.to_owned()
        };
        let advertised = ItemId::parse(&identifier)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("invalid notifier item".into()))?;
        check_service_owner(connection, &advertised.name, sender).await?;
        let id = ItemId {
            name: sender.to_owned(),
            path: advertised.path.clone(),
        };
        if self.items.contains_key(&id) {
            return Ok(());
        }
        if self.items.len() >= MAX_ITEMS
            || self.items.keys().filter(|item| item.name == sender).count() >= MAX_ITEMS_PER_OWNER
        {
            return Err(zbus::fdo::Error::LimitsExceeded(
                "too many tray items".into(),
            ));
        }
        self.items.insert(id, advertised.name.clone());
        Self::status_notifier_item_registered(&emitter, &advertised.identifier()).await?;
        self.registered_status_notifier_items_changed(&emitter)
            .await?;
        Ok(())
    }

    async fn register_status_notifier_host(
        &mut self,
        service: &str,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = header
            .sender()
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("missing sender".into()))?
            .as_str();
        let name = if service.starts_with('/') {
            sender
        } else {
            service
        };
        check_service_owner(connection, name, sender).await?;
        if self.hosts.contains_key(sender) {
            return Ok(());
        }
        if self.hosts.len() >= MAX_HOSTS {
            return Err(zbus::fdo::Error::LimitsExceeded(
                "too many tray hosts".into(),
            ));
        }
        self.hosts.insert(sender.to_owned(), name.to_owned());
        Self::status_notifier_host_registered(&emitter).await?;
        self.is_status_notifier_host_registered_changed(&emitter)
            .await?;
        Ok(())
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        !self.hosts.is_empty()
    }

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|(id, service)| format!("{service}{}", id.path))
            .collect()
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

async fn check_service_owner(
    connection: &Connection,
    service: &str,
    sender: &str,
) -> zbus::fdo::Result<()> {
    let name = BusName::try_from(service)
        .map_err(|_| zbus::fdo::Error::InvalidArgs("invalid notifier service".into()))?;
    if service == sender {
        return Ok(());
    }
    let owner = DBusProxy::new(connection)
        .await?
        .get_name_owner(name)
        .await?;
    if owner.as_str() != sender {
        return Err(zbus::fdo::Error::AccessDenied(
            "notifier service must belong to the caller".into(),
        ));
    }
    Ok(())
}

async fn watch_owners(
    connection: Connection,
    mut signals: MessageStream,
    wake: Arc<Notify>,
) -> Result<()> {
    let local = connection
        .object_server()
        .interface::<_, Watcher>(WATCHER_PATH)
        .await?;
    while let Some(signal) = poll_fn(|cx| Pin::new(&mut signals).poll_next(cx)).await {
        let signal = signal?;
        let body = signal.body();
        let (name, old, new): (&str, &str, &str) = body.deserialize()?;
        if name == WATCHER {
            wake.notify_one();
        }
        if old.is_empty() || old == new {
            continue;
        }
        let mut state = local.get_mut().await;
        let mut removed = Vec::new();
        state.items.retain(|id, service| {
            if id.name == old && (id.name == name || service == name) {
                removed.push(format!("{service}{}", id.path));
                return false;
            }
            true
        });
        let had_hosts = !state.hosts.is_empty();
        state
            .hosts
            .retain(|owner, service| owner != old || (owner != name && service != name));
        if had_hosts && state.hosts.is_empty() {
            state
                .is_status_notifier_host_registered_changed(local.signal_emitter())
                .await?;
        }
        if !removed.is_empty() {
            for identifier in removed {
                Watcher::status_notifier_item_unregistered(local.signal_emitter(), &identifier)
                    .await?;
            }
            state
                .registered_status_notifier_items_changed(local.signal_emitter())
                .await?;
            wake.notify_one();
        }
    }
    Ok(())
}

pub async fn events(tx: Sender<Message>) {
    loop {
        {
            let connection =
                zbus::connection::Builder::session().method_timeout(Duration::from_secs(2));
            let observed: Result<()> = async {
                let connection = connection
                    .serve_at(WATCHER_PATH, Watcher::default())
                    .build()
                    .await?;
                let dbus = DBusProxy::new(&connection).await?;
                let mut signal_tasks = JoinSet::new();
                let wake = Arc::new(Notify::new());
                let owner_signals = MatchRule::builder()
                    .msg_type(Type::Signal)
                    .sender("org.freedesktop.DBus")
                    .interface("org.freedesktop.DBus")
                    .member("NameOwnerChanged")
                    .build()?;
                let signals = MessageStream::for_match_rule(owner_signals, &connection, None).await?;
                let owner_connection = connection.clone();
                let owner_wake = wake.clone();
                signal_tasks.spawn(async move {
                    let _ = watch_owners(owner_connection, signals, owner_wake).await;
                });
                let local = connection
                    .object_server()
                    .interface::<_, Watcher>(WATCHER_PATH)
                    .await?;
                let (registered, registered_rx) = watch::channel(Vec::new());
                let item_signals = MatchRule::builder()
                    .msg_type(Type::Signal)
                    .interface(ITEM)
                    .build()?;
                if let Ok(signals) =
                    MessageStream::for_match_rule(item_signals, &connection, None).await
                {
                    // Drain signals even during a scan so they cannot block method replies.
                    signal_tasks.spawn(watch_item_signals(signals, registered_rx, wake.clone()));
                }
                let my_name = connection.unique_name().context("get notifier host name")?;
                let mut last_owner = None;
                let icons = Arc::new(Mutex::new(FileIcons::default()));
                loop {
                    let name = BusName::try_from(WATCHER)?;
                    if !dbus.name_has_owner(name.clone()).await? {
                        // Join a host that wins the race. Never replace Waybar's watcher.
                        let _ = connection
                            .request_name_with_flags(WATCHER, RequestNameFlags::DO_NOT_QUEUE)
                            .await;
                    }
                    let owner = dbus.get_name_owner(name).await?;
                    let watcher =
                        Proxy::new(&connection, owner.as_str(), WATCHER_PATH, WATCHER).await?;
                    if last_owner.as_ref() != Some(&owner) {
                        watcher
                            .call::<_, _, ()>("RegisterStatusNotifierHost", &my_name.as_str())
                            .await?;
                    }
                    let own_watcher = owner.as_str() == my_name.as_str();
                    last_owner = Some(owner.clone());
                    let candidates = if own_watcher {
                        let mut candidates: Vec<_> = local
                            .get()
                            .await
                            .items
                            .iter()
                            .map(|(id, service)| (id.clone(), service.clone()))
                            .collect();
                        candidates.sort_unstable_by(|(left, left_service), (right, right_service)| {
                            (left_service, &left.path).cmp(&(right_service, &right.path))
                        });
                        candidates
                    } else {
                        let identifiers: Vec<String> = watcher
                            .get_property("RegisteredStatusNotifierItems")
                            .await?;
                        external_candidates(&dbus, identifiers).await
                    };
                    registered.send_replace(
                        candidates.iter().map(|(id, _)| id.clone()).collect()
                    );
                    let items = probe_items(&connection, candidates, &icons).await;
                    tx.send(Message::Tray(Some(Tray {
                        connection: connection.clone(),
                        items,
                    })))
                    .await?;
                    // Coalesce bursts (e.g. a new icon and title for the same change).
                    // Keep the periodic scan for silent items and watcher changes.
                    let earliest = Instant::now() + Duration::from_millis(30);
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = wake.notified() => tokio::time::sleep_until(earliest).await,
                        _ = signal_tasks.join_next() => anyhow::bail!("tray D-Bus signal listener stopped"),
                    }
                }
            }
            .await;
            if observed.is_err() && tx.send(Message::Tray(None)).await.is_err() {
                return;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn external_candidates(
    dbus: &DBusProxy<'_>,
    identifiers: Vec<String>,
) -> Vec<(ItemId, String)> {
    let deadline = Instant::now() + OWNER_LOOKUP_TIMEOUT;
    let mut aliases = HashMap::new();
    let mut counts = HashMap::new();
    let mut seen = BTreeSet::new();
    let mut candidates = Vec::new();
    for mut id in identifiers
        .into_iter()
        .take(MAX_ITEMS)
        .filter_map(|s| ItemId::parse(&s))
    {
        let service = id.name.clone();
        let owner = if let Some(cached) = aliases.get(&service) {
            cached
        } else {
            let Ok(name) = BusName::try_from(service.as_str()) else {
                continue;
            };
            let Ok(owner) = timeout_at(deadline, dbus.get_name_owner(name)).await else {
                break;
            };
            let owner = owner.ok().map(|name| name.to_string());
            aliases.entry(service.clone()).or_insert(owner)
        };
        let Some(owner) = owner else { continue };
        id.name.clone_from(owner);
        let count = counts.entry(id.name.clone()).or_insert(0);
        if *count < MAX_ITEMS_PER_OWNER && seen.insert(id.clone()) {
            *count += 1;
            candidates.push((id, service));
        }
    }
    candidates
}

async fn probe_items(
    connection: &Connection,
    candidates: Vec<(ItemId, String)>,
    icons: &Arc<Mutex<FileIcons>>,
) -> Vec<Item> {
    let permits = Arc::new(Semaphore::new(MAX_PARALLEL_PROBES));
    let mut probes = JoinSet::new();
    for (index, (id, service)) in candidates.into_iter().enumerate() {
        let connection = connection.clone();
        let icons = icons.clone();
        let permits = permits.clone();
        probes.spawn(async move {
            let _permit = permits.acquire().await.ok()?;
            let item = timeout(PROBE_TIMEOUT, read_item(&connection, id, &service, &icons))
                .await
                .ok()?
                .ok()??;
            Some((index, item))
        });
    }
    let deadline = Instant::now() + SCAN_TIMEOUT;
    let mut items = Vec::new();
    while let Ok(Some(probe)) = timeout_at(deadline, probes.join_next()).await {
        if let Ok(Some(item)) = probe {
            items.push(item);
        }
    }
    items.sort_unstable_by_key(|(index, _)| *index);
    items.into_iter().map(|(_, item)| item).collect()
}

async fn watch_item_signals(
    mut signals: MessageStream,
    registered: watch::Receiver<Vec<ItemId>>,
    wake: Arc<Notify>,
) {
    while let Some(Ok(signal)) = poll_fn(|cx| Pin::new(&mut signals).poll_next(cx)).await {
        let header = signal.header();
        let (Some(owner), Some(path), Some(member)) =
            (header.sender(), header.path(), header.member())
        else {
            continue;
        };
        if item_signal_matches(
            &registered.borrow(),
            owner.as_str(),
            path.as_str(),
            member.as_str(),
        ) {
            wake.notify_one();
        }
    }
}

fn item_signal_matches(registered: &[ItemId], owner: &str, path: &str, member: &str) -> bool {
    matches!(
        member,
        "NewTitle"
            | "NewToolTip"
            | "NewIcon"
            | "NewAttentionIcon"
            | "NewStatus"
            | "NewIconThemePath"
    ) && registered
        .iter()
        .any(|id| id.name == owner && id.path == path)
}

#[derive(Default)]
struct FileIcons(HashMap<(String, Option<String>), Icon>);

impl FileIcons {
    fn get(&mut self, name: &str, custom: Option<&str>) -> Option<Icon> {
        if !valid_icon_name(name) {
            return None;
        }
        let path = Path::new(name);
        let custom = if path.is_absolute() {
            None
        } else {
            Some(custom.filter(|path| Path::new(path).is_absolute())?)
        };
        let key = (name.to_owned(), custom.map(str::to_owned));
        if let Some(icon) = self.0.get(&key) {
            return Some(icon.clone());
        }
        let icon = match custom {
            Some(root) => private_icon(Path::new(root), themed_name(name)?),
            None => file_icon(path),
        }?;
        if self.0.len() >= 128 {
            self.0.clear();
        }
        self.0.insert(key, icon.clone());
        Some(icon)
    }
}

async fn read_item(
    connection: &Connection,
    id: ItemId,
    service: &str,
    icons: &Mutex<FileIcons>,
) -> Result<Option<Item>> {
    let proxy = Proxy::new(connection, id.name.as_str(), id.path.as_str(), ITEM).await?;
    let status = proxy
        .get_property::<String>("Status")
        .await
        .unwrap_or_default();
    if status == "Passive" {
        return Ok(None);
    }
    let title = proxy
        .get_property::<String>("Title")
        .await
        .unwrap_or_default();
    let app_id = proxy.get_property::<String>("Id").await.unwrap_or_default();
    let attention = status == "NeedsAttention";
    let icon_name = proxy
        .get_property::<String>(if attention {
            "AttentionIconName"
        } else {
            "IconName"
        })
        .await
        .unwrap_or_default();
    let custom_theme = proxy.get_property::<String>("IconThemePath").await.ok();
    let mut icon = icons
        .lock()
        .ok()
        .and_then(|mut cache| cache.get(&icon_name, custom_theme.as_deref()));
    let mut themed_icon = None;
    if icon.is_none() {
        themed_icon = themed_name(&icon_name).map(str::to_owned);
        let pictures = proxy
            .get_property::<Pixmaps>(if attention {
                "AttentionIconPixmap"
            } else {
                "IconPixmap"
            })
            .await
            .unwrap_or_default();
        icon = pixmap(pictures);
    }
    let tooltip = proxy.get_property::<Tooltip>("ToolTip").await.ok();
    let label = item_label(
        tooltip.as_ref().map_or("", |hint| &hint.2),
        &title,
        &app_id,
        service,
    );
    let is_menu = proxy.get_property("ItemIsMenu").await.unwrap_or(false);
    Ok(Some(Item {
        label,
        id,
        themed_icon,
        icon,
        is_menu,
    }))
}

fn item_label(tooltip: &str, title: &str, app_id: &str, service: &str) -> String {
    [tooltip, title, app_id, service]
        .into_iter()
        .filter(|part| !part.starts_with(':'))
        .map(|part| {
            // A status icon identifier sometimes appears in the title or app ID.
            let marker = "_status_icon";
            let label = part
                .rsplit_once(marker)
                .filter(|(_, suffix)| {
                    suffix.is_empty()
                        || suffix.strip_prefix('_').is_some_and(|instance| {
                            !instance.is_empty()
                                && instance.bytes().all(|byte| byte.is_ascii_digit())
                        })
                })
                .map_or(part, |(name, _)| name);
            label
                .chars()
                .filter(|ch| !ch.is_control())
                .take(120)
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .find(|part| !part.is_empty())
        .unwrap_or_else(|| "Tray item".into())
}

fn pixmap(pictures: Pixmaps) -> Option<Icon> {
    const MAX_INPUT_SIDE: i32 = 512;
    const MAX_RASTER_SIDE: i32 = 36;
    let (width, height, mut pixels) = pictures
        .into_iter()
        .filter(|(width, height, pixels)| {
            (1..=MAX_INPUT_SIDE).contains(width)
                && (1..=MAX_INPUT_SIDE).contains(height)
                && pixels.len() == (*width as usize) * (*height as usize) * 4
        })
        .min_by_key(|(w, h, _)| (w.abs_diff(18) + h.abs_diff(18), -(w * h)))?;
    let longest = width.max(height);
    let downscale = longest > MAX_RASTER_SIDE;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.rotate_left(1);
        if downscale {
            // Filter transparent pixels in premultiplied space so edges keep their color.
            let alpha = u16::from(pixel[3]);
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
    }
    if downscale {
        let raster = ::image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
        let target = |side: i32| ((side * MAX_RASTER_SIDE + longest / 2) / longest).max(1);
        let width = target(width);
        let height = target(height);
        let pixels = ::image::imageops::resize(
            &raster,
            width as u32,
            height as u32,
            ::image::imageops::FilterType::Triangle,
        )
        .into_raw();
        return Some(Icon {
            width,
            height,
            rgba: pixels.into(),
            premultiplied: true,
        });
    }
    Some(Icon {
        width,
        height,
        rgba: pixels.into(),
        premultiplied: false,
    })
}

fn valid_icon_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
}

fn themed_name(name: &str) -> Option<&str> {
    let name = [".png", ".svg", ".xpm"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name);
    (valid_icon_name(name) && !name.contains('/') && !matches!(name, "." | "..")).then_some(name)
}

fn private_icon(root: &Path, name: &str) -> Option<Icon> {
    if !root.is_dir() {
        return None;
    }
    for extension in ["png", "svg"] {
        let file = format!("{name}.{extension}");
        if let Some(icon) = file_icon(&root.join(&file)) {
            return Some(icon);
        }
        for theme in ["", "hicolor", "Adwaita", "breeze", "Papirus"] {
            let theme = root.join(theme);
            for size in [
                "22x22", "24x24", "16x16", "32x32", "48x48", "scalable", "symbolic",
            ] {
                for category in ["status", "apps", "devices", "actions"] {
                    if let Some(icon) = file_icon(&theme.join(size).join(category).join(&file)) {
                        return Some(icon);
                    }
                }
            }
        }
    }
    None
}

fn file_icon(path: &Path) -> Option<Icon> {
    const LIMIT: u64 = 512 * 1024;
    let fd = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .ok()?;
    let file = File::from(fd);
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    match path.extension()?.to_str()? {
        "svg" => render_svg_icon(&bytes),
        "png" => {
            let reader =
                ::image::ImageReader::with_format(Cursor::new(bytes), ::image::ImageFormat::Png);
            let mut reader = reader;
            let mut limits = ::image::Limits::default();
            limits.max_image_width = Some(512);
            limits.max_image_height = Some(512);
            limits.max_alloc = Some(4 * 1024 * 1024);
            reader.limits(limits);
            let image = reader.decode().ok()?.into_rgba8();
            Some(Icon {
                width: image.width() as i32,
                height: image.height() as i32,
                rgba: image.into_raw().into(),
                premultiplied: false,
            })
        }
        _ => None,
    }
}

fn render_svg_icon(bytes: &[u8]) -> Option<Icon> {
    use resvg::{tiny_skia, usvg};
    const SIZE: u32 = 36;
    let options = usvg::Options {
        // Tray icons supplied over D-Bus must not resolve external resources.
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    // Parse plain XML only. Tray metadata can select the file, so reject
    // compressed SVGs and DTD expansion and cap the number of XML nodes.
    let xml = std::str::from_utf8(bytes).ok()?;
    let document = usvg::roxmltree::Document::parse_with_options(
        xml,
        usvg::roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 16_384,
        },
    )
    .ok()?;
    if document
        .descendants()
        .any(|node| node.ancestors().nth(64).is_some())
    {
        return None;
    }
    let tree = usvg::Tree::from_xmltree(&document, &options).ok()?;
    let width = tree.size().width();
    let height = tree.size().height();
    let scale = SIZE as f32 / width.max(height);
    let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(
        (SIZE as f32 - width * scale) / 2.0,
        (SIZE as f32 - height * scale) / 2.0,
    );
    let mut pixmap = tiny_skia::Pixmap::new(SIZE, SIZE)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(Icon {
        width: SIZE as i32,
        height: SIZE as i32,
        rgba: pixmap.take().into(),
        premultiplied: true,
    })
}

#[derive(Clone, Copy, Debug)]
pub enum Click {
    Primary,
    Secondary,
    Context,
}

pub async fn click(connection: &Connection, item: Item, click: Click) -> Result<Option<Menu>> {
    let proxy = Proxy::new(
        connection,
        item.id.name.as_str(),
        item.id.path.as_str(),
        ITEM,
    )
    .await?;
    let method = match click {
        Click::Secondary => "SecondaryActivate",
        Click::Primary if !item.is_menu => "Activate",
        _ => {
            if let Ok(path) = proxy.get_property::<zbus::OwnedObjectPath>("Menu").await
                && path.as_str() != "/"
                && let Ok(menu) = menu_at(connection, item.id.clone(), path.to_string(), 0).await
                && menu
                    .entries
                    .iter()
                    .any(|entry| matches!(entry, Entry::Item(_)))
            {
                return Ok(Some(menu));
            }
            "ContextMenu"
        }
    };
    proxy.call::<_, _, ()>(method, &(0_i32, 0_i32)).await?;
    Ok(None)
}

type Properties = HashMap<String, OwnedVariant>;
type Layout = (i32, Properties, Vec<OwnedVariant>);

pub async fn menu_at(
    connection: &Connection,
    item: ItemId,
    path: String,
    parent: i32,
) -> Result<Menu> {
    let proxy = Proxy::new(connection, item.name.as_str(), path.as_str(), MENU).await?;
    let _ = proxy.call::<_, _, bool>("AboutToShow", &(parent,)).await;
    let properties = [
        "label",
        "visible",
        "enabled",
        "type",
        "children-display",
        "toggle-type",
        "toggle-state",
    ];
    let (_, layout): (u32, Layout) = proxy
        .call("GetLayout", &(parent, 1_i32, properties.as_slice()))
        .await?;
    let entries = layout
        .2
        .into_iter()
        .take(40)
        .filter_map(|child| menu_entry(child.try_into().ok()?))
        .collect();
    Ok(Menu {
        item,
        path,
        parent,
        entries,
    })
}

fn menu_entry((id, props, _): Layout) -> Option<Entry> {
    let get_string = |key| props.get(key).and_then(|v| <&str>::try_from(v).ok());
    let get_bool = |key| props.get(key).and_then(|v| bool::try_from(v).ok());
    if get_bool("visible") == Some(false) {
        return None;
    }
    if get_string("type") == Some("separator") {
        return Some(Entry::Separator);
    }

    let checked = match props
        .get("toggle-state")
        .and_then(|value| i32::try_from(value).ok())
    {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => None,
    };
    let toggle = match (get_string("toggle-type"), checked) {
        (Some("checkmark"), Some(checked)) => Some(Toggle::Checkmark(checked)),
        (Some("radio"), Some(checked)) => Some(Toggle::Radio(checked)),
        _ => None,
    };
    Some(Entry::Item(MenuItem {
        id,
        label: menu_label(get_string("label")?),
        enabled: get_bool("enabled") != Some(false),
        submenu: get_string("children-display") == Some("submenu"),
        toggle,
    }))
}

fn menu_label(text: &str) -> String {
    let mut characters = text.chars().filter(|ch| !ch.is_control());
    std::iter::from_fn(|| match characters.next()? {
        '_' => characters.next(),
        character => Some(character),
    })
    .take(100)
    .collect()
}

pub async fn activate_entry(connection: &Connection, menu: Menu, id: i32) -> Result<()> {
    ensure!(
        menu.entries
            .iter()
            .any(|entry| matches!(entry, Entry::Item(item) if item.id == id && item.enabled && !item.submenu)),
        "tray menu entry unavailable"
    );
    let proxy = Proxy::new(
        connection,
        menu.item.name.as_str(),
        menu.path.as_str(),
        MENU,
    )
    .await?;
    let event_data = zbus::Variant::I32(0);
    proxy
        .call::<_, _, ()>("Event", &(id, "clicked", event_data, 0u32))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_visible_menu_separators_and_item_state() {
        let separator = HashMap::from([("type".into(), zbus::Str::from("separator").into())]);
        assert_eq!(
            menu_entry((1, separator.clone(), Vec::new())),
            Some(Entry::Separator)
        );
        let mut hidden = separator;
        hidden.insert("visible".into(), false.into());
        assert_eq!(menu_entry((2, hidden, Vec::new())), None);

        let item = HashMap::from([
            ("label".into(), zbus::Str::from("_Network__lab\n").into()),
            ("enabled".into(), false.into()),
            ("children-display".into(), zbus::Str::from("submenu").into()),
            ("toggle-type".into(), zbus::Str::from("radio").into()),
            ("toggle-state".into(), 1_i32.into()),
        ]);
        assert_eq!(
            menu_entry((3, item, Vec::new())),
            Some(Entry::Item(MenuItem {
                id: 3,
                label: "Network_lab".into(),
                enabled: false,
                submenu: true,
                toggle: Some(Toggle::Radio(true)),
            }))
        );
    }

    #[derive(Default)]
    struct ExampleNotifier {
        paused: bool,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl ExampleNotifier {
        #[zbus(property)]
        fn title(&self) -> &str {
            "Fixture_status_icon_1"
        }

        #[zbus(property)]
        fn tool_tip(&self) -> Tooltip {
            let label = if self.paused { "Paused" } else { "Automatic" };
            (String::new(), Vec::new(), label.into(), String::new())
        }

        #[zbus(property)]
        fn icon_pixmap(&self) -> Pixmaps {
            vec![(1, 1, vec![255, if self.paused { 255 } else { 0 }, 0, 0])]
        }

        async fn activate(
            &mut self,
            _x: i32,
            _y: i32,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<()> {
            self.paused = !self.paused;
            Self::new_tool_tip(&emitter).await?;
            Self::new_icon(&emitter).await?;
            Ok(())
        }

        #[zbus(signal)]
        async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    }

    #[tokio::test]
    #[ignore = "requires an isolated D-Bus session"]
    async fn notifier_changes_refresh_before_the_next_poll() -> Result<()> {
        const NAME: &str = "org.example.RailTrayFixture";
        let (send, mut receive) = tokio::sync::mpsc::channel(8);
        let events = tokio::spawn(events(send));
        let fixture = zbus::connection::Builder::session()
            .name(NAME)
            .serve_at("/StatusNotifierItem", ExampleNotifier::default())
            .build()
            .await?;
        let watcher = Proxy::new(&fixture, WATCHER, WATCHER_PATH, WATCHER).await?;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if watcher
                    .call::<_, _, ()>("RegisterStatusNotifierItem", &(NAME,))
                    .await
                    .is_ok()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        let (connection, initial) =
            tokio::time::timeout(Duration::from_secs(5), next_item(&mut receive, "Automatic"))
                .await??;
        assert_eq!(
            &*initial.icon.as_ref().context("missing initial icon")?.rgba,
            &[0, 0, 0, 255]
        );

        let clicked_at = Instant::now();
        click(&connection, initial, Click::Primary).await?;
        let (_, updated) =
            tokio::time::timeout(Duration::from_secs(1), next_item(&mut receive, "Paused"))
                .await??;
        assert_eq!(
            &*updated.icon.context("missing updated icon")?.rgba,
            &[255, 0, 0, 255]
        );
        eprintln!("Tray updated {:?} after activation", clicked_at.elapsed());
        let mut unregistered = watcher
            .receive_signal("StatusNotifierItemUnregistered")
            .await?;
        fixture.release_name(NAME).await?;
        let notification = timeout(
            Duration::from_secs(1),
            poll_fn(|cx| Pin::new(&mut unregistered).poll_next(cx)),
        )
        .await?
        .context("tray unregistration signal stream closed")?;
        let body = notification.body();
        assert_eq!(
            body.deserialize::<String>()?,
            format!("{NAME}/StatusNotifierItem")
        );
        timeout(Duration::from_secs(1), async {
            loop {
                if let Message::Tray(Some(tray)) =
                    receive.recv().await.context("tray observer stopped")?
                    && tray.items.is_empty()
                {
                    return Ok::<_, anyhow::Error>(());
                }
            }
        })
        .await??;

        watcher
            .call::<_, _, ()>("RegisterStatusNotifierItem", &("/StatusNotifierItem",))
            .await?;
        let (_, item) =
            timeout(Duration::from_secs(5), next_item(&mut receive, "Paused")).await??;
        assert_eq!(
            item.id.name,
            fixture
                .unique_name()
                .context("missing fixture name")?
                .as_str()
        );
        events.abort();
        Ok(())
    }

    async fn next_item(
        receive: &mut tokio::sync::mpsc::Receiver<Message>,
        expected: &str,
    ) -> Result<(Connection, Item)> {
        loop {
            let message = receive.recv().await.context("tray observer stopped")?;
            if let Message::Tray(Some(tray)) = message
                && let Some(item) = tray.items.into_iter().find(|item| item.label == expected)
            {
                return Ok((tray.connection, item));
            }
        }
    }

    #[test]
    fn accepts_service_and_explicit_item_paths() {
        assert_eq!(
            ItemId::parse("org.example.Item").unwrap().path,
            "/StatusNotifierItem"
        );
        assert_eq!(ItemId::parse(":1.6/Item7").unwrap().path, "/Item7");
        assert!(ItemId::parse("/Item7").is_none());
    }

    #[test]
    fn refreshes_only_for_the_registered_item_and_supported_signals() {
        let registered = [ItemId::parse(":1.6/StatusNotifierItem").unwrap()];
        assert!(item_signal_matches(
            &registered,
            ":1.6",
            "/StatusNotifierItem",
            "NewToolTip"
        ));
        assert!(!item_signal_matches(
            &registered,
            ":1.7",
            "/StatusNotifierItem",
            "NewIcon"
        ));
        assert!(!item_signal_matches(
            &registered,
            ":1.6",
            "/OtherItem",
            "NewTitle"
        ));
        assert!(!item_signal_matches(
            &registered,
            ":1.6",
            "/StatusNotifierItem",
            "OtherSignal"
        ));
    }

    #[test]
    fn prefers_tooltip_titles_and_keeps_icon_identifiers_out_of_tray_labels() {
        assert_eq!(
            item_label(" Example App ", "Internal title", "example", "org.example"),
            "Example App"
        );
        assert_eq!(
            item_label("", "Bitwarden_status_icon_1", "", ":1.24"),
            "Bitwarden"
        );
        assert_eq!(
            item_label("", "\n", "App\0 Name", "org.example"),
            "App Name"
        );
        assert_eq!(item_label("", "", "", ":1.24"), "Tray item");
    }

    #[test]
    fn validates_tray_pixmap_dimensions() {
        assert!(pixmap(vec![(512, 512, vec![0; 5])]).is_none());
        assert!(pixmap(vec![(513, 1, vec![0; 513 * 4])]).is_none());
        assert!(pixmap(vec![(1, 1, vec![255, 0, 0, 0])]).is_some());
    }

    #[test]
    fn downscales_large_argb_icons_in_premultiplied_space() {
        let image = pixmap(vec![(512, 512, [128, 240, 40, 60].repeat(512 * 512))]).unwrap();
        assert_eq!((image.width, image.height), (36, 36));
        assert!(image.premultiplied);
        assert_eq!(image.rgba.len(), 36 * 36 * 4);
        assert_eq!(&image.rgba[..4], &[120, 20, 30, 128]);

        let wide = pixmap(vec![(512, 256, [255, 0, 0, 0].repeat(512 * 256))]).unwrap();
        assert_eq!((wide.width, wide.height), (36, 18));
    }

    #[test]
    fn passes_only_bare_names_to_the_desktop_theme() {
        assert_eq!(
            themed_name("drive-removable-media-usb-pendrive"),
            Some("drive-removable-media-usb-pendrive")
        );
        assert_eq!(themed_name("com.example.App.svg"), Some("com.example.App"));
        for name in ["", ".", "..", "../icon", "/app/icon.svg", "bad\0name"] {
            assert_eq!(themed_name(name), None, "{name:?}");
        }
    }

    #[test]
    fn renders_plain_svg_without_dtd_expansion() {
        let icon = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <rect width="8" height="8" fill="red"/>
        </svg>"#;
        let raster = render_svg_icon(icon).unwrap();
        assert_eq!((raster.width, raster.height), (36, 36));
        assert_eq!(&raster.rgba[..4], &[255, 0, 0, 255]);

        let with_dtd = [
            b"<!DOCTYPE svg [<!ENTITY test 'ignored'>]>".as_slice(),
            icon.as_slice(),
        ]
        .concat();
        assert!(render_svg_icon(&with_dtd).is_none());
    }
}
