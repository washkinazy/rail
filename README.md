# Vantage

Vantage is a Rust and GTK 4 status panel for Niri. It displays a fixed top
panel on each output and follows the desktop GTK settings.

- Click a workspace to focus it, or scroll through the workspaces on that monitor.
- See active microphone and video capture streams. The camera indicator uses
  the existing `~/.local/bin/waybar-camera` helper, including its device checks.
- Read the time and hover over the clock for the calendar.
- See CPU and memory use and click either to open btop.
- Scroll over volume to adjust the default output, right-click to mute, or
  left-click to open pavucontrol-qt. Vantage uses WirePlumber directly through
  `wpctl` and refreshes on mixer events from `pactl subscribe`.
- See the default network connection and Wi-Fi signal when available.
- Use StatusNotifier tray icons and menus. Vantage registers as a second tray
  host when Waybar owns the watcher and provides a watcher when needed.
- Open the existing session menu from the Session button.

## Local use

Install Podman and Just on the host. The Fedora build container supplies Rust
and the development libraries. `just install` builds the release binary there
and copies it to `~/.local/bin/vantage`.

```sh
just install
~/.local/bin/vantage daemon
```

The daemon runs in the foreground and can be stopped with Ctrl+C when started
from a terminal. Run `just uninstall` to remove the local binary.

Use `just test` for the Rust tests and the isolated D-Bus tray test, or
`just check` for the full source checks. Build outputs and Cargo downloads are
cached under `target/podman/`. Set `VANTAGE_FEDORA=rawhide` to select Rawhide.

The installed binary runs on the host and needs `gtk4` and `gtk4-layer-shell`
at runtime. Use the Fedora build target that matches your host.

Vantage uses Niri IPC, Wayland layer shell, the session D-Bus, and common Fedora
desktop utilities. Audio and privacy use `wpctl`, `pactl`, and `pw-dump`.
Network status uses `ip` and `nmcli`. The btop, mixer, camera, and session
actions expect the same programs or scripts used by the existing panel.

Theme selection, configuration, module placement, and systemd units are tracked
in [TODO.md](TODO.md).

## Fedora RPM

```sh
sudo dnf copr enable washkinazy/vShell
sudo dnf install vantage
```

The RPM installs `/usr/bin/vantage`. Update a session command that points directly
to a local build before switching it to the packaged executable.

See [release and COPR setup](packaging/COPR.md).
