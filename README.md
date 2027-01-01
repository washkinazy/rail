# Rail

Rail is a Rust and GTK 4 status panel for Niri. It displays a fixed top
panel on each output and follows the desktop GTK settings.

- Click a workspace to focus it, or scroll through the workspaces on that monitor.
- See active microphone and video capture streams. The camera indicator uses
  the existing `~/.local/bin/waybar-camera` helper, including its device checks.
- Click the clock to open a calendar beneath it. Use the arrows to browse months.
  Click the clock again or click outside the calendar to dismiss it.
- See CPU and memory use and click either to open btop.
- Scroll over volume to adjust the default output, right-click to mute, or
  left-click to open pavucontrol-qt. Rail uses WirePlumber directly through
  `wpctl` and refreshes on mixer events from `pactl subscribe`.
- See the default network connection and Wi-Fi signal when available.
- Use StatusNotifier tray icons and menus. Rail registers as a second tray
  host when Waybar owns the watcher and provides a watcher when needed.
- Open the existing session menu from the Session button.

## Local development

Install Podman and Just on the host. The Fedora build container supplies Rust
and the development libraries. `just run` builds the debug binary in Podman and
runs it in the foreground on your host, using the current graphical session.
Run it from a terminal in Niri. To build the debug binary on its own, use
`just debug`.

```sh
just run
```

If `rail.service` is running, stop it with `systemctl --user stop rail.service`
before using `just run`. Rail allows one instance per Wayland display. Press
Ctrl+C to stop the debug panel and run `systemctl --user start rail.service` to
bring the installed panel back.

Use `just test` for the Rust tests and the isolated D-Bus tray test, or
`just check` for the full source checks. Build outputs and Cargo downloads are
cached under `target/podman/`. Set `RAIL_FEDORA=rawhide` to select Rawhide.

Both debug and installed binaries run on the host and need `gtk4` and
`gtk4-layer-shell` at runtime. Use the Fedora build target that matches your
host.

Rail uses Niri IPC, Wayland layer shell, the session D-Bus, and common Fedora
desktop utilities. Audio and privacy use `wpctl`, `pactl`, and `pw-dump`.
Network status uses `ip` and `nmcli`. The btop, mixer, camera, and session
actions expect the same programs or scripts used by the existing panel.

## Local installation

`just install` builds the release in Podman and installs `~/.local/bin/rail` and
`${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/rail.service`. The unit can be
started from Niri’s startup configuration or from the running Wayland session.

```sh
just install
systemctl --user daemon-reload
systemctl --user start rail.service
```

After reinstalling, run `systemctl --user daemon-reload` and
`systemctl --user restart rail.service` to run the new build. To uninstall, stop
the service, run `just uninstall`, and reload the user manager.

Theme selection, configuration, and module placement are tracked in
[TODO.md](TODO.md).

## Fedora RPM

```sh
sudo dnf copr enable washkinazy/vShell
sudo dnf install rail
```

The RPM installs `/usr/bin/rail` and the shared user unit
`/usr/lib/systemd/user/rail.service`. It replaces older Vantage RPMs on upgrade.
If switching from a local install, remove it first so the packaged unit takes
effect. Start the packaged panel with `systemctl --user start rail.service`.

See [release and COPR setup](packaging/COPR.md).
