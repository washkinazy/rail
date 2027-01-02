# Rail

Rail is a Rust and GTK 4 status panel for Wayland. It displays a fixed top
panel on each output and follows the desktop GTK settings.

See the [module guide and previews](docs/modules.md) for the full catalog and
where the icons and styles come from.

- Click a workspace to switch to it, or scroll through the workspaces on that
  monitor.
- See microphone, screen sharing or video capture, and camera activity in
  separate amber icon boxes. Hover for details. Inactive indicators disappear.
- Click the clock to open a calendar beneath it. Use the arrows to browse months.
  Click the clock again or click outside the calendar to dismiss it.
- See CPU and memory use and click either to open btop.
- Scroll over volume to adjust the default output, right-click to mute, or
  left-click to open pavucontrol-qt. Rail uses WirePlumber directly through
  `wpctl` and refreshes on mixer events from `pactl subscribe`.
- See the default network connection and Wi-Fi signal. A question-mark badge
  means Rail could not determine the connection state. A circle-slash badge
  means there is no default route.
- Use StatusNotifier tray icons and menus. Rail registers as a second tray
  host when Waybar owns the watcher and provides a watcher when needed. It
  uses the active GTK icon theme for named icons and also accepts icons
  provided by the application. Right-click an icon to open its GTK context menu
  below the bar, and click outside the menu to dismiss it.
- Open the existing session menu from the Session button.

## Local development

Install Podman and Just on the host. The Fedora build container supplies Rust
and the development libraries. `just run` builds the debug binary in Podman and
runs it in the foreground on your host, using the current graphical session.
Run it from a terminal in your Wayland session. To build the debug binary on
its own, use `just debug`.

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

Rail uses Wayland layer shell for the panel and Niri IPC for workspaces on
Niri. On Umbriel 1.1.0 and Hyprland 0.57.2 it uses `ext-workspace-v1`.
Workspace highlighting, clicks, and scrolling were tested in isolated
single-monitor sessions on all three compositors. Panel startup and per-display
instance behavior were also tested in nested Niri 26.04 sessions. The tray
uses the session D-Bus, and Bluetooth uses BlueZ on the system D-Bus.
Modules with external dependencies use the following commands when enabled.

| Feature | Commands |
| --- | --- |
| Volume | `wpctl` controls the default output and `pactl` reports mixer changes. |
| Microphone and video capture | `pw-dump` monitors active PipeWire streams. |
| Camera device status | The optional `~/.local/bin/waybar-camera` helper checks camera devices. |
| Network | `ip` reports default routes and `nmcli` adds connection and Wi-Fi details. |

The default CPU, memory, volume, and session click actions also need their
respective launchers. See [Click actions and icons](#click-actions-and-icons).

## Configuration

Rail reads `${XDG_CONFIG_HOME:-$HOME/.config}/rail/config.kdl` on startup. Copy
[the example](config.example.kdl) to that path to start with the default layout.
`rail --check-config` validates the file without opening the panel. After
editing the file, rerun `just run` or restart `rail.service`.
Use `just run --check-config` to validate with the debug build.

```kdl
layout {
    left {
        module "workspaces"
        text "|"
        module "sysinfo"
    }
    middle {
        module "clock"
    }
    right {
        module "network"
        module "bluetooth"
        module "volume"
        module "systray"
        separator
        module "session"
    }
}

clock {
    format "%a %b %d · %I:%M %p"
}

workspaces {
    style "circles"
    label 1 "web"
}
```

- Sections render entries in order. If you define `layout`, omitted sections
  stay empty. Omit a module to hide it. Each module can appear once.
- Modules are `workspaces`, `clock`, `sysinfo` (CPU and RAM), `network`,
  `bluetooth`, `volume`, `privacy` (microphone, sharing, and camera), `systray`,
  and `session`. `text` adds literal text and `separator` adds a vertical divider.
  Bluetooth reads status from BlueZ when available.
- `clock.format` uses [strftime format specifiers](https://docs.rs/chrono/latest/chrono/format/strftime/).
  Clicking the clock still opens the calendar.
- Workspace styles are `names` (the default, with numbers for unnamed
  workspaces), `numbers`, and `circles`. Use `label INDEX "text"` to override
  an individual workspace's label on each output. Set `active-circle` and
  `inactive-circle` to choose different glyphs for the `circles` style.
  See [Workspaces](docs/modules.md#workspaces) for how Rail orders and numbers
  workspaces. To run the rest of the panel without the workspace strip, remove
  `module "workspaces"` from your layout.

### Reusable separators

Define `separator "│"` at the top level. Every `separator` entry in the layout
then displays that string. Without a top-level definition, `separator` draws a
GTK vertical divider. Use `text "|"` for a one-off literal anywhere in a section.

### Click actions and icons

```kdl
separator "│"
icons #true

modules {
    sysinfo { on-click "kitty" "-e" "btop"; }
    volume { on-click "pavucontrol-qt"; }
    network { on-click "nm-connection-editor"; }
    bluetooth { on-click "blueman-manager"; }
    session { on-click "~/.local/bin/session-menu"; }
}
```

Each `on-click` starts an executable on primary click. Write the executable and
each argument as a separate quoted string. Rail passes the arguments directly
and expands a leading `~/` in the executable path. Choose a program installed
on your system. Set `on-click #null` to disable the action. Volume scrolling and
right-click mute work independently of the primary click action.

| Module | Default primary click | Built-in icons |
| --- | --- | --- |
| `sysinfo` | Open btop in Kitty from CPU or RAM | CPU and RAM |
| `volume` | Open `pavucontrol-qt` | Speaker and muted speaker |
| `network` | None | Ethernet and Wi-Fi, with separate unknown and offline badges |
| `privacy` | None | Microphone, screen sharing, and camera |
| `bluetooth` | None | Bluetooth and Bluetooth off |
| `session` | Run `~/.local/bin/session-menu` | Power button |

`icons #true` enables Rail's bundled icons for these modules. CPU, RAM, and
volume keep their percentage values. Wi-Fi shows signal strength when it is
available, and Bluetooth shows the connected device count when nonzero. Put
`icons #false` inside a module's block to keep its text, or use `icons #true`
inside a block to enable just that module's icons. Existing configs default to
text. Privacy indicators and the unknown and offline network states always use
icons. Network badges follow the last known Wi-Fi or Ethernet connection and
use the Ethernet port if no connection type is known yet. The icons follow the
GTK theme and are built into the executable.

### Bluetooth

Add `module "bluetooth"` to a layout section to show adapter and connection
status. Rail reads BlueZ and shows connected device names in a tooltip. Set a
Bluetooth `on-click` command to open your preferred settings app.

## Local installation

`just install` builds the release in Podman and installs `~/.local/bin/rail` and
`${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/rail.service`. Start the unit
from the running Wayland session or from your compositor's startup
configuration after it makes `WAYLAND_DISPLAY` available to the systemd user
manager.

```sh
just install
systemctl --user daemon-reload
systemctl --user start rail.service
```

After reinstalling, run `systemctl --user daemon-reload` and
`systemctl --user restart rail.service` to run the new build. To uninstall, stop
the service, run `just uninstall`, and reload the user manager.

Theme selection and panel position are tracked in [TODO.md](TODO.md).

## Fedora RPM

```sh
sudo dnf copr enable washkinazy/wayland-utils
sudo dnf install rail
```

The RPM installs `/usr/bin/rail` and the shared user unit
`/usr/lib/systemd/user/rail.service`. It replaces older Vantage RPMs on upgrade.
If switching from a local install, remove it first so the packaged unit takes
effect. Start the packaged panel with `systemctl --user start rail.service`.

See [release and COPR setup](packaging/COPR.md).
