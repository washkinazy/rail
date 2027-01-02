mod niri;
mod wayland;

use std::{env, path::PathBuf, time::Duration};

use tokio::{
    runtime::Runtime,
    sync::mpsc::{self, Sender},
};

use crate::Message;

const RETRY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Niri(u64),
    Wayland { connection: u64, number: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    pub target: Option<Target>,
    pub output: String,
    pub index: usize,
    pub name: Option<String>,
    pub active: bool,
    pub urgent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub entries: Vec<Workspace>,
    pub sole_output: Option<String>,
}

impl Snapshot {
    pub fn for_output(&self, connector: Option<&str>, monitor_count: u32) -> Vec<&Workspace> {
        let output = if connector.is_none() && monitor_count == 1 {
            self.sole_output.as_deref()
        } else {
            connector
        };
        let mut matches: Vec<_> = self
            .entries
            .iter()
            .filter(|workspace| Some(workspace.output.as_str()) == output)
            .collect();
        matches.sort_by_key(|workspace| workspace.index);
        matches
    }
}

pub fn start(runtime: &Runtime, messages: Sender<Message>) -> Sender<Target> {
    let (focus, mut requests) = mpsc::channel(8);
    let display = env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    if let Some(socket) = niri::socket(&display) {
        runtime.spawn(niri::events(socket.clone(), messages));
        runtime.spawn(async move {
            while let Some(Target::Niri(id)) = requests.recv().await {
                if let Err(error) = niri::focus(&socket, id).await {
                    eprintln!("rail: focus workspace. {error:#}");
                }
            }
        });
    } else if let Some(runtime_dir) = env::var_os("XDG_RUNTIME_DIR") {
        runtime.spawn(wayland::events(
            PathBuf::from(runtime_dir).join(display),
            messages,
            requests,
        ));
    }
    focus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_uses_the_sole_output_when_the_connector_explicitly_differs() {
        let mut snapshot = Snapshot {
            entries: vec![Workspace {
                target: None,
                output: "DP-1".into(),
                index: 1,
                name: None,
                active: true,
                urgent: false,
            }],
            sole_output: Some("DP-1".into()),
        };
        assert_eq!(snapshot.for_output(Some("DP-1"), 2).len(), 1);
        assert!(snapshot.for_output(Some("DP-2"), 1).is_empty());
        assert_eq!(snapshot.for_output(None, 1).len(), 1);
        assert!(snapshot.for_output(None, 2).is_empty());
        snapshot.sole_output = None;
        assert!(snapshot.for_output(None, 1).is_empty());
    }
}
