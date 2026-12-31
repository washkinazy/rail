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

Build with Rust and Just. On Fedora, install `gtk4-devel` and
`gtk4-layer-shell-devel` before building.

```sh
just install
~/.local/bin/vantage daemon
```

The daemon runs in the foreground and can be stopped with Ctrl+C when started
from a terminal. Run `just uninstall` to remove the local binary.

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
