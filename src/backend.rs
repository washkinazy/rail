use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use niri_ipc::{Action, Event, Reply, Request, Workspace, WorkspaceReferenceArg};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    process::Command,
    sync::{Mutex, mpsc::Sender},
    time::{interval, sleep, timeout},
};

use crate::Message;

const RETRY: Duration = Duration::from_secs(2);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(4);

pub async fn command(program: &str, args: &[&str]) -> Result<String> {
    let output = timeout(
        COMMAND_TIMEOUT,
        Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .with_context(|| format!("{program} timed out"))?
    .with_context(|| format!("start {program}"))?;
    ensure!(
        output.status.success(),
        "{program} exited with {}",
        output.status
    );
    String::from_utf8(output.stdout).with_context(|| format!("read {program} output"))
}

#[derive(Clone, Debug)]
pub enum Launch {
    Monitor,
    Mixer,
    Session,
    Command(Vec<String>),
}

impl Launch {
    pub fn run(&self) -> io::Result<()> {
        let mut command = match self {
            Self::Monitor => {
                let mut command = std::process::Command::new("kitty");
                command.args(["--class", "btop", "-e", "btop"]);
                command
            }
            Self::Mixer => std::process::Command::new("pavucontrol-qt"),
            Self::Session => std::process::Command::new(
                home_script("session-menu").ok_or(io::ErrorKind::NotFound)?,
            ),
            Self::Command(argv) => {
                let (program, args) = argv.split_first().ok_or(io::ErrorKind::InvalidInput)?;
                let program = match program.strip_prefix("~/") {
                    Some(relative) => {
                        PathBuf::from(env::var_os("HOME").ok_or(io::ErrorKind::NotFound)?)
                            .join(relative.trim_start_matches('/'))
                    }
                    None => PathBuf::from(program),
                };
                let mut command = std::process::Command::new(program);
                command.args(args);
                command
            }
        };
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

fn home_script(name: &str) -> Option<PathBuf> {
    env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin").join(name))
}

pub async fn focus(id: u64) -> Result<()> {
    timeout(COMMAND_TIMEOUT, async {
        let mut socket = niri_connection().await?;
        send_niri(
            &mut socket,
            Request::Action(Action::FocusWorkspace {
                reference: WorkspaceReferenceArg::Id(id),
                skip_animation: false,
            }),
        )
        .await?;
        let mut reply = String::new();
        BufReader::new(socket).read_line(&mut reply).await?;
        serde_json::from_str::<Reply>(&reply)?.map_err(anyhow::Error::msg)?;
        Ok(())
    })
    .await
    .context("focus workspace timed out")?
}

async fn niri_connection() -> Result<UnixStream> {
    let path = env::var_os("NIRI_SOCKET").context("NIRI_SOCKET is not set")?;
    UnixStream::connect(path).await.context("connect to Niri")
}

async fn send_niri(socket: &mut UnixStream, request: Request) -> Result<()> {
    let mut data = serde_json::to_vec(&request)?;
    data.push(b'\n');
    socket.write_all(&data).await?;
    Ok(())
}

pub async fn workspace_events(tx: Sender<Message>) {
    loop {
        let mut workspaces = Vec::new();
        let _: Result<()> = async {
            let mut socket = niri_connection().await?;
            send_niri(&mut socket, Request::EventStream).await?;
            let mut events = BufReader::new(socket).lines();
            let line = events
                .next_line()
                .await?
                .context("Niri closed its event stream")?;
            serde_json::from_str::<Reply>(&line)?.map_err(anyhow::Error::msg)?;
            while let Some(line) = events.next_line().await? {
                if let Ok(event) = serde_json::from_str::<Event>(&line)
                    && apply_workspace_event(&mut workspaces, event)
                {
                    tx.send(Message::Workspaces(Some(workspaces.clone())))
                        .await?;
                }
            }
            Ok(())
        }
        .await;
        if tx.send(Message::Workspaces(None)).await.is_err() {
            return;
        }
        sleep(RETRY).await;
    }
}

fn apply_workspace_event(workspaces: &mut Vec<Workspace>, event: Event) -> bool {
    match event {
        Event::WorkspacesChanged {
            workspaces: snapshot,
        } => {
            *workspaces = snapshot;
            true
        }
        Event::WorkspaceActivated { id, focused } => {
            let Some(output) = workspaces
                .iter()
                .find(|workspace| workspace.id == id)
                .map(|workspace| workspace.output.clone())
            else {
                return false;
            };
            for workspace in workspaces {
                if workspace.output == output {
                    workspace.is_active = workspace.id == id;
                }
                if focused {
                    workspace.is_focused = workspace.id == id;
                }
            }
            true
        }
        Event::WorkspaceUrgencyChanged { id, urgent } => {
            let Some(workspace) = workspaces.iter_mut().find(|workspace| workspace.id == id) else {
                return false;
            };
            workspace.is_urgent = urgent;
            true
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Audio {
    pub level: u32,
    pub muted: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum AudioAction {
    Raise,
    Lower,
    Mute,
}

const DEFAULT_SINK: &str = "@DEFAULT_AUDIO_SINK@";

pub async fn change_audio(lock: Arc<Mutex<()>>, action: AudioAction) -> Result<Option<Audio>> {
    let _guard = lock.lock().await;
    let args = match action {
        AudioAction::Raise => ["set-volume", "--limit", "1.0", DEFAULT_SINK, "5%+"].as_slice(),
        AudioAction::Lower => ["set-volume", "--limit", "1.0", DEFAULT_SINK, "5%-"].as_slice(),
        AudioAction::Mute => ["set-mute", DEFAULT_SINK, "toggle"].as_slice(),
    };
    command("wpctl", args).await?;
    Ok(audio_state().await)
}

async fn audio_state() -> Option<Audio> {
    let response = command("wpctl", &["get-volume", DEFAULT_SINK]).await.ok()?;
    let mut fields = response.split_ascii_whitespace();
    if fields.next() != Some("Volume:") {
        return None;
    }
    let volume: f64 = fields.next()?.parse().ok()?;
    if !volume.is_finite() || volume.is_sign_negative() {
        return None;
    }
    Some(Audio {
        level: (volume * 100.0).round() as u32,
        muted: fields.next() == Some("[MUTED]"),
    })
}

pub async fn audio_events(tx: Sender<Message>) {
    loop {
        let child = Command::new("pactl")
            .arg("subscribe")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        let mut previous = audio_state().await;
        if tx.send(Message::Audio(previous)).await.is_err() {
            return;
        }
        if let Ok(mut child) = child
            && let Some(stdout) = child.stdout.take()
        {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.contains(" on sink ")
                    && !line.contains(" on server ")
                    && !line.contains(" on card ")
                {
                    continue;
                }
                let current = audio_state().await;
                if current != previous {
                    previous = current;
                    if tx.send(Message::Audio(current)).await.is_err() {
                        return;
                    }
                }
            }
        }
        sleep(RETRY).await;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Privacy {
    pub microphone: Vec<String>,
    pub screen: Vec<String>,
}

pub async fn privacy_events(tx: Sender<Message>) {
    loop {
        let disconnected = monitor_privacy(&tx).await;
        if disconnected.is_err() && tx.send(Message::Privacy(None)).await.is_err() {
            return;
        }
        sleep(RETRY).await;
    }
}

async fn monitor_privacy(tx: &Sender<Message>) -> Result<()> {
    let mut child = Command::new("pw-dump")
        .args(["--monitor", "--no-colors"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .context("read PipeWire monitoring data")?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut graph = BTreeMap::new();
    let mut last = None;
    loop {
        let read = stdout.read(&mut chunk);
        let count = if last.is_none() {
            timeout(COMMAND_TIMEOUT, read).await?
        } else {
            read.await
        }?;
        ensure!(count > 0, "PipeWire disconnected");
        data.extend_from_slice(&chunk[..count]);
        ensure!(
            data.len() <= 16 * 1024 * 1024,
            "PipeWire update is too large"
        );
        loop {
            let mut stream = serde_json::Deserializer::from_slice(&data).into_iter::<Vec<Value>>();
            match stream.next() {
                Some(Ok(update)) => {
                    data.drain(..stream.byte_offset());
                    for node in update {
                        if let Some(id) = node["id"].as_u64() {
                            if node.get("info") == Some(&Value::Null) {
                                graph.remove(&id);
                            } else if graph.contains_key(&id)
                                || node["type"] == "PipeWire:Interface:Node"
                            {
                                merge(graph.entry(id).or_insert(Value::Null), node);
                            }
                        }
                    }
                    let next = privacy_state(&graph);
                    if last.as_ref() != Some(&next) {
                        last = Some(next.clone());
                        tx.send(Message::Privacy(Some(next))).await?;
                    }
                }
                Some(Err(error)) if !error.is_eof() => bail!("{error}"),
                _ => break,
            }
        }
    }
}

fn merge(old: &mut Value, new: Value) {
    if let (Some(old), Value::Object(new)) = (old.as_object_mut(), &new) {
        for (key, value) in new {
            if value.is_null() {
                old.remove(key);
            } else {
                merge(old.entry(key.clone()).or_insert(Value::Null), value.clone());
            }
        }
    } else {
        *old = new;
    }
}

fn privacy_state(graph: &BTreeMap<u64, Value>) -> Privacy {
    let mut microphone = BTreeSet::new();
    let mut screen = BTreeSet::new();
    for node in graph
        .values()
        .filter(|node| node["info"]["state"] == "running")
    {
        let props = &node["info"]["props"];
        let class = props["media.class"].as_str().unwrap_or_default();
        let target = if class.starts_with("Stream/Input/Audio")
            && props["stream.monitor"] != "true"
            && props["stream.monitor"] != true
        {
            &mut microphone
        } else if class.starts_with("Stream/Input/Video") {
            &mut screen
        } else {
            continue;
        };
        let label = [
            "application.name",
            "pipewire.access.portal.app_id",
            "node.description",
            "node.name",
        ]
        .into_iter()
        .find_map(|key| props[key].as_str())
        .unwrap_or("Unknown application");
        target.insert(
            label
                .chars()
                .filter(|ch| !ch.is_control())
                .take(120)
                .collect(),
        );
    }
    Privacy {
        microphone: microphone.into_iter().collect(),
        screen: screen.into_iter().collect(),
    }
}

#[derive(Clone, Debug)]
pub struct Metrics {
    pub cpu: Option<u8>,
    pub memory: Option<(u8, u64, u64)>,
}

#[derive(Clone, Debug)]
pub struct Network {
    pub link: NetworkLink,
    pub details: String,
}

#[derive(Clone, Copy, Debug)]
pub enum NetworkLink {
    Offline,
    Ethernet,
    Wifi(Option<u8>),
    Other,
}

#[derive(Clone, Debug)]
pub struct Camera {
    pub details: String,
    pub unavailable: bool,
}

pub async fn periodic(tx: Sender<Message>, metrics: bool, net: bool, capture: bool) {
    let mut counter = metrics.then(cpu_counters).flatten();
    let mut cpu_timer = interval(Duration::from_secs(5));
    let mut privacy_timer = interval(Duration::from_secs(2));
    cpu_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    privacy_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = cpu_timer.tick(), if metrics => {
                let next = cpu_counters();
                let cpu = counter.zip(next).and_then(|((old_idle, old_total), (idle, total))| {
                    let total = total.checked_sub(old_total)?;
                    let idle = idle.checked_sub(old_idle)?;
                    (total > 0).then(|| percent(total.saturating_sub(idle), total))
                });
                counter = next;
                let metrics = Metrics { cpu, memory: memory() };
                if tx.send(Message::Metrics(metrics)).await.is_err() { return; }
            }
            _ = privacy_timer.tick(), if net || capture => {
                let (network, camera) = tokio::join!(
                    async { if net { network().await } else { None } },
                    async { if capture { camera().await } else { None } },
                );
                if (net && tx.send(Message::Network(network)).await.is_err())
                    || (capture && tx.send(Message::Camera(camera)).await.is_err()) { return; }
            }
            else => return,
        }
    }
}

fn percent(value: u64, total: u64) -> u8 {
    ((u128::from(value) * 100 / u128::from(total)).min(100)) as u8
}

fn cpu_counters() -> Option<(u64, u64)> {
    let contents = fs::read_to_string("/proc/stat").ok()?;
    let line = contents.lines().next()?.strip_prefix("cpu ")?;
    let fields = line
        .split_ascii_whitespace()
        .take(8)
        .map(str::parse::<u64>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    let idle = fields.get(3)? + fields.get(4)?;
    Some((idle, fields.iter().sum()))
}

fn memory() -> Option<(u8, u64, u64)> {
    let contents = fs::read_to_string("/proc/meminfo").ok()?;
    let value = |key: &str| {
        contents.lines().find_map(|line| {
            line.strip_prefix(key)?
                .split_ascii_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
    };
    let total = value("MemTotal:")?;
    let used = total.saturating_sub(value("MemAvailable:")?);
    (total > 0).then(|| (percent(used, total), used, total))
}

async fn network() -> Option<Network> {
    let routes = command("ip", &["-j", "route", "show", "default"])
        .await
        .ok()?;
    let primary = match route_interface(&routes) {
        Some(route) => Some(route),
        None => command("ip", &["-j", "-6", "route", "show", "default"])
            .await
            .ok()
            .as_deref()
            .and_then(route_interface),
    };
    let Some((device, gateway)) = primary else {
        return Some(Network {
            link: NetworkLink::Offline,
            details: "No default network route".into(),
        });
    };
    if device.is_empty() || device == "." || device == ".." || device.contains('/') {
        return None;
    }
    let path = PathBuf::from("/sys/class/net").join(&device);
    let interface = device.as_str();
    let connection = command(
        "nmcli",
        &[
            "-g",
            "GENERAL.CONNECTION,GENERAL.TYPE",
            "device",
            "show",
            interface,
        ],
    )
    .await
    .ok();
    let mut properties = connection.as_deref().unwrap_or_default().lines();
    let name = properties.next().filter(|v| !v.is_empty() && *v != "--");
    let connection_type = properties.next();
    let wifi = connection_type == Some("wifi") || path.join("wireless").exists();
    let signal = if wifi {
        let wireless = command(
            "nmcli",
            &[
                "-t",
                "-f",
                "ACTIVE,SIGNAL",
                "device",
                "wifi",
                "list",
                "ifname",
                interface,
                "--rescan",
                "no",
            ],
        )
        .await
        .ok();
        wireless.and_then(|data| {
            data.lines()
                .find_map(|line| line.strip_prefix("yes:")?.parse::<u8>().ok())
        })
    } else {
        None
    };
    let link = if wifi {
        NetworkLink::Wifi(signal)
    } else if connection_type == Some("ethernet") {
        NetworkLink::Ethernet
    } else {
        NetworkLink::Other
    };
    let details = [name, Some(interface), gateway.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
    Some(Network { link, details })
}

fn route_interface(routes: &str) -> Option<(String, Option<String>)> {
    let routes: Vec<Value> = serde_json::from_str(routes).ok()?;
    let route = routes
        .iter()
        .filter(|route| route["dev"].is_string())
        .min_by_key(|route| route["metric"].as_u64().unwrap_or(0))?;
    Some((
        route["dev"].as_str()?.to_owned(),
        route["gateway"].as_str().map(str::to_owned),
    ))
}

async fn camera() -> Option<Camera> {
    let unavailable = || Camera {
        details: "Camera monitoring unavailable".into(),
        unavailable: true,
    };
    let path = home_script("waybar-camera")?;
    let output = command(path.to_str()?, &[]).await;
    let Ok(data) = output else {
        return Some(unavailable());
    };
    let Ok(camera) = serde_json::from_str::<Value>(&data) else {
        return Some(unavailable());
    };
    if camera["text"].as_str().is_none_or(str::is_empty) {
        return None;
    }
    Some(Camera {
        details: camera["tooltip"]
            .as_str()
            .unwrap_or("Camera in use")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#x27;", "'")
            .replace("&amp;", "&"),
        unavailable: camera["class"] == "error",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn captures_only_running_inputs_and_excludes_output_monitors() {
        let node = |class, state, monitor, owner| {
            json!({
                "info": {
                    "state": state,
                    "props": {"media.class": class, "stream.monitor": monitor, "application.name": owner}
                }
            })
        };
        let graph = BTreeMap::from([
            (
                1,
                node("Stream/Input/Audio", "running", false, "Microphone app"),
            ),
            (
                2,
                node("Stream/Input/Audio", "running", true, "Output monitor"),
            ),
            (
                3,
                node("Stream/Input/Video", "running", false, "Screen app"),
            ),
            (4, node("Stream/Input/Audio", "idle", false, "Idle app")),
        ]);
        assert_eq!(
            privacy_state(&graph),
            Privacy {
                microphone: vec!["Microphone app".into()],
                screen: vec!["Screen app".into()]
            }
        );
    }

    #[test]
    fn network_prefers_the_default_route_with_lower_metric() {
        let routes =
            r#"[{"dev":"wlan0","metric":600},{"dev":"eth0","metric":100,"gateway":"192.0.2.1"}]"#;
        assert_eq!(
            route_interface(routes),
            Some(("eth0".into(), Some("192.0.2.1".into())))
        );
    }
}
