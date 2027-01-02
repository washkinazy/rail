use std::{
    collections::{HashMap, HashSet},
    io,
    os::fd::AsFd,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{
    io::Interest,
    net::UnixStream,
    sync::mpsc::{Receiver, Sender},
    time::{sleep, timeout},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    backend::{ObjectId, WaylandError},
    event_created_child,
    protocol::{wl_output, wl_registry},
};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1 as group, ext_workspace_handle_v1 as handle,
    ext_workspace_manager_v1 as manager,
};

use super::{RETRY, Snapshot, Target, Workspace};
use crate::Message;

const START_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Default)]
struct State {
    connection: u64,
    next_workspace: u64,
    manager: Option<(u32, manager::ExtWorkspaceManagerV1)>,
    outputs: HashMap<ObjectId, Output>,
    groups: HashMap<ObjectId, HashSet<ObjectId>>,
    entries: HashMap<ObjectId, Entry>,
    pending: Option<Snapshot>,
    finished: bool,
}

struct Output {
    global: u32,
    name: Option<String>,
    proxy: wl_output::WlOutput,
}

struct Entry {
    number: u64,
    proxy: handle::ExtWorkspaceHandleV1,
    group: Option<ObjectId>,
    name: Option<String>,
    coordinates: Vec<u32>,
    active: bool,
    urgent: bool,
    hidden: bool,
    can_activate: bool,
}

impl State {
    fn activate(&self, target: Target) {
        let Target::Wayland { connection, number } = target else {
            return;
        };
        if connection == self.connection
            && let Some((_, manager)) = &self.manager
            && let Some(entry) = self.entries.values().find(|entry| entry.number == number)
            && entry.can_activate
            && !entry.hidden
            && let Some(outputs) = entry
                .group
                .as_ref()
                .and_then(|group| self.groups.get(group))
            && outputs.iter().any(|id| self.outputs.contains_key(id))
        {
            entry.proxy.activate();
            manager.commit();
        }
    }

    fn snapshot(&self) -> Snapshot {
        let mut outputs = Vec::new();
        for (id, group_outputs) in &self.groups {
            let mut entries: Vec<_> = self
                .entries
                .values()
                .filter(|entry| entry.group.as_ref() == Some(id) && !entry.hidden)
                .collect();
            // If a group has named and numeric workspaces, some compositors omit
            // coordinates for the whole group. Keep numeric names in natural order.
            if entries.iter().all(|entry| !entry.coordinates.is_empty()) {
                entries.sort_unstable_by(|a, b| {
                    a.coordinates
                        .cmp(&b.coordinates)
                        .then(a.number.cmp(&b.number))
                });
            } else {
                entries.sort_unstable_by_key(|entry| {
                    let name = entry.name.as_deref().unwrap_or_default();
                    (name.parse::<u64>().unwrap_or(u64::MAX), name, entry.number)
                });
            }
            for output in group_outputs {
                let Some(name) = self
                    .outputs
                    .get(output)
                    .and_then(|output| output.name.as_ref())
                else {
                    continue;
                };
                outputs.extend(entries.iter().enumerate().map(|(index, entry)| Workspace {
                    target: entry.can_activate.then_some(Target::Wayland {
                        connection: self.connection,
                        number: entry.number,
                    }),
                    output: name.clone(),
                    index: index + 1,
                    name: entry.name.clone(),
                    active: entry.active,
                    urgent: entry.urgent,
                }));
            }
        }
        outputs.sort_unstable_by(|a, b| a.output.cmp(&b.output).then(a.index.cmp(&b.index)));
        let sole_output = if self.outputs.len() == 1 {
            self.outputs
                .values()
                .next()
                .and_then(|output| output.name.clone())
        } else {
            None
        };
        Snapshot {
            entries: outputs,
            sole_output,
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "ext_workspace_manager_v1" if state.manager.is_none() => {
                    state.manager = Some((name, registry.bind(name, 1, queue, ())));
                }
                "wl_output" if version >= 4 => {
                    let proxy: wl_output::WlOutput = registry.bind(name, 4, queue, ());
                    state.outputs.insert(
                        proxy.id(),
                        Output {
                            global: name,
                            name: None,
                            proxy,
                        },
                    );
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if state
                    .manager
                    .as_ref()
                    .is_some_and(|(global, _)| *global == name)
                {
                    state.finished = true;
                }
                state.outputs.retain(|_, output| {
                    if output.global == name {
                        output.proxy.release();
                        false
                    } else {
                        true
                    }
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(output) = state.outputs.get_mut(&output.id())
        {
            output.name = Some(name);
        }
    }
}

impl Dispatch<manager::ExtWorkspaceManagerV1, ()> for State {
    event_created_child!(State, manager::ExtWorkspaceManagerV1, [
        manager::EVT_WORKSPACE_GROUP_OPCODE => (group::ExtWorkspaceGroupHandleV1, ()),
        manager::EVT_WORKSPACE_OPCODE => (handle::ExtWorkspaceHandleV1, ())
    ]);

    fn event(
        state: &mut Self,
        _: &manager::ExtWorkspaceManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            manager::Event::WorkspaceGroup { workspace_group } => {
                state.groups.insert(workspace_group.id(), HashSet::new());
            }
            manager::Event::Workspace { workspace } => {
                state.next_workspace += 1;
                state.entries.insert(
                    workspace.id(),
                    Entry {
                        number: state.next_workspace,
                        proxy: workspace,
                        group: None,
                        name: None,
                        coordinates: Vec::new(),
                        active: false,
                        urgent: false,
                        hidden: false,
                        can_activate: false,
                    },
                );
            }
            manager::Event::Done => state.pending = Some(state.snapshot()),
            manager::Event::Finished => state.finished = true,
            _ => {}
        }
    }
}

impl Dispatch<group::ExtWorkspaceGroupHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        group: &group::ExtWorkspaceGroupHandleV1,
        event: group::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = group.id();
        let Some(outputs) = state.groups.get_mut(&id) else {
            return;
        };
        match event {
            group::Event::OutputEnter { output } => {
                outputs.insert(output.id());
            }
            group::Event::OutputLeave { output } => {
                outputs.remove(&output.id());
            }
            group::Event::WorkspaceEnter { workspace } => {
                if let Some(entry) = state.entries.get_mut(&workspace.id()) {
                    entry.group = Some(id);
                }
            }
            group::Event::WorkspaceLeave { workspace } => {
                if let Some(entry) = state.entries.get_mut(&workspace.id())
                    && entry.group.as_ref() == Some(&id)
                {
                    entry.group = None;
                }
            }
            group::Event::Removed => {
                state.groups.remove(&id);
                group.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<handle::ExtWorkspaceHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        workspace: &handle::ExtWorkspaceHandleV1,
        event: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = workspace.id();
        let Some(entry) = state.entries.get_mut(&id) else {
            return;
        };
        match event {
            handle::Event::Name { name } => entry.name = Some(name),
            handle::Event::Coordinates { coordinates } => {
                entry.coordinates = coordinates
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| u32::from_ne_bytes(*bytes))
                    .collect();
            }
            handle::Event::State { state } => {
                let flags = match state {
                    WEnum::Value(flags) => flags,
                    WEnum::Unknown(bits) => handle::State::from_bits_truncate(bits),
                };
                entry.active = flags.contains(handle::State::Active);
                entry.urgent = flags.contains(handle::State::Urgent);
                entry.hidden = flags.contains(handle::State::Hidden);
            }
            handle::Event::Capabilities { capabilities } => {
                let flags = match capabilities {
                    WEnum::Value(flags) => flags,
                    WEnum::Unknown(bits) => handle::WorkspaceCapabilities::from_bits_truncate(bits),
                };
                entry.can_activate = flags.contains(handle::WorkspaceCapabilities::Activate);
            }
            handle::Event::Removed => {
                state.entries.remove(&id);
                workspace.destroy();
            }
            _ => {}
        }
    }
}

fn socket_error(error: WaylandError) -> io::Error {
    match error {
        WaylandError::Io(error) => error,
        error => io::Error::other(error),
    }
}

async fn session(
    path: &Path,
    connection: u64,
    messages: &Sender<Message>,
    requests: &mut Receiver<Target>,
) -> Result<()> {
    let socket = timeout(START_TIMEOUT, UnixStream::connect(path)).await??;
    // Tokio tracks readiness on the original socket while Wayland owns a duplicate.
    let conn = Connection::from_socket(socket.as_fd().try_clone_to_owned()?.into())?;
    let mut queue = conn.new_event_queue();
    let mut state = State {
        connection,
        ..State::default()
    };
    conn.display().get_registry(&queue.handle(), ());
    let start_deadline = sleep(START_TIMEOUT);
    tokio::pin!(start_deadline);
    let mut shown = None;
    loop {
        queue.dispatch_pending(&mut state)?;
        if state.finished {
            bail!("the compositor closed its workspace manager");
        }
        if let Some(workspaces) = state.pending.take()
            && shown.as_ref() != Some(&workspaces)
        {
            if messages
                .send(Message::Workspaces(Some(workspaces.clone())))
                .await
                .is_err()
            {
                return Ok(());
            }
            shown = Some(workspaces);
        }
        timeout(
            START_TIMEOUT,
            socket.async_io(Interest::WRITABLE, || conn.flush().map_err(socket_error)),
        )
        .await
        .context("flush workspace requests")??;

        let Some(read) = queue.prepare_read() else {
            continue;
        };
        tokio::select! {
            ready = socket.readable() => {
                ready?;
                if let Err(error) = socket.try_io(Interest::READABLE, || read.read().map_err(socket_error))
                    && error.kind() != io::ErrorKind::WouldBlock
                {
                    return Err(error.into());
                }
            }
            request = requests.recv() => {
                drop(read);
                let Some(request) = request else { return Ok(()) };
                state.activate(request);
            }
            _ = &mut start_deadline, if shown.is_none() => {
                bail!("the compositor did not provide ext-workspace-v1 state");
            }
        }
    }
}

pub(super) async fn events(
    path: PathBuf,
    messages: Sender<Message>,
    mut requests: Receiver<Target>,
) {
    let mut connection = 0;
    let mut warned = false;
    loop {
        connection += 1;
        match session(&path, connection, &messages, &mut requests).await {
            Ok(()) => return,
            Err(error) if !warned => {
                eprintln!("rail: Workspaces unavailable. {error:#}");
                warned = true;
            }
            Err(_) => {}
        }
        if messages.send(Message::Workspaces(None)).await.is_err() {
            return;
        }
        sleep(RETRY).await;
    }
}
