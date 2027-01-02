use std::{
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use niri_ipc::{Action, Event, Reply, Request, Workspace as NiriWorkspace, WorkspaceReferenceArg};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::mpsc::Sender,
    time::{sleep, timeout},
};

use super::{RETRY, Snapshot, Target, Workspace};
use crate::Message;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(4);

pub(super) async fn focus(path: &Path, id: u64) -> Result<()> {
    timeout(COMMAND_TIMEOUT, async {
        let mut socket = UnixStream::connect(path).await.context("connect to Niri")?;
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

pub(super) fn socket(display: &OsStr) -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os("NIRI_SOCKET")?);
    let name = path.file_name()?.to_str()?;
    // Niri's socket name incorporates the Wayland socket and the compositor PID.
    // A nested compositor may inherit NIRI_SOCKET from its parent.
    let prefix = format!("niri.{}.", Path::new(display).file_name()?.to_str()?);
    if let Some(pid) = name
        .strip_prefix(&prefix)
        .and_then(|suffix| suffix.strip_suffix(".sock"))
        && pid.parse::<u32>().is_ok()
    {
        return Some(path);
    }
    let niri_desktop = env::var("XDG_CURRENT_DESKTOP").ok().is_some_and(|desktop| {
        desktop
            .split(':')
            .any(|entry| entry.eq_ignore_ascii_case("niri"))
    });
    // Keep custom socket paths usable for sessions explicitly identified as Niri.
    (niri_desktop && !name.starts_with("niri.")).then_some(path)
}

async fn send_niri(socket: &mut UnixStream, request: Request) -> Result<()> {
    let mut data = serde_json::to_vec(&request)?;
    data.push(b'\n');
    socket.write_all(&data).await?;
    Ok(())
}

pub(super) async fn events(path: PathBuf, tx: Sender<Message>) {
    loop {
        let mut workspaces = Vec::new();
        let _: Result<()> = async {
            let mut socket = UnixStream::connect(&path)
                .await
                .context("connect to Niri")?;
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
                    let entries: Vec<_> = workspaces
                        .iter()
                        .filter_map(|entry| {
                            Some(Workspace {
                                target: Some(Target::Niri(entry.id)),
                                output: entry.output.clone()?,
                                index: usize::from(entry.idx),
                                name: entry.name.clone(),
                                active: entry.is_active,
                                urgent: entry.is_urgent,
                            })
                        })
                        .collect();
                    let sole_output = entries.first().and_then(|first| {
                        entries
                            .iter()
                            .all(|entry| entry.output == first.output)
                            .then(|| first.output.clone())
                    });
                    tx.send(Message::Workspaces(Some(Snapshot {
                        entries,
                        sole_output,
                    })))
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

fn apply_workspace_event(workspaces: &mut Vec<NiriWorkspace>, event: Event) -> bool {
    match event {
        Event::WorkspacesChanged {
            workspaces: snapshot,
        } => {
            *workspaces = snapshot;
            true
        }
        Event::WorkspaceActivated { id, .. } => {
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
