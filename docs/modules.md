# Rail modules

Add modules to the left, middle, or right section of your `layout`. Each module can
appear once. Omit a module to hide it. A `text` entry adds a literal label, and a
`separator` entry draws a GTK divider or uses your configured separator string.
See the [example configuration](../config.example.kdl).

![Rail module gallery showing the panel controls in text and icon modes](images/rail-module-gallery.png)

| Module | What it shows | Interaction and dependencies |
| --- | --- | --- |
| `workspaces` | Workspaces on the current output, with active and urgent states. Use names, numbers, circles, or custom labels. | Click a workspace to switch to it or scroll to move to an adjacent workspace on that output. See [Workspaces](#workspaces) for compositor support. |
| `clock` | Local time and date using your `clock.format` [strftime format](https://docs.rs/chrono/latest/chrono/format/strftime/). | Click to open the calendar. Use the arrows to browse months. Click the clock again or click outside to dismiss it. |
| `sysinfo` | CPU and RAM usage from Linux `/proc`. Hover over RAM to see used and total memory. An em dash means a reading is unavailable. | Click either value to open btop in Kitty by default. The readings work independently of those launchers. |
| `volume` | Default output volume or muted state. | Scroll to adjust the level, right-click to toggle mute, or click to open `pavucontrol-qt` by default. Rail uses `wpctl` for audio control and `pactl` for mixer events. |
| `network` | Default connection type, Wi-Fi signal percentage when available, or an offline or unavailable badge. Hover for available connection, interface, and gateway details. | Uses `ip` for route state and `nmcli` for connection and signal details. Set a primary click action to open a network settings app. |
| `bluetooth` | Adapter status and connected-device count. Hover to see device names or why status is unavailable. | Uses BlueZ on the system D-Bus. Add the module to your layout and set a primary click action if you want it to open a Bluetooth settings app. |
| `privacy` | Separate icons for active microphone input, screen sharing or PipeWire video capture, and camera use. | Hover to see application names or camera details when available. Uses `pw-dump` for PipeWire streams and the optional `~/.local/bin/waybar-camera` helper for camera devices. |
| `systray` | StatusNotifier items from desktop applications. Hover to see the application's label. | Click to activate an item or open its menu, middle-click for secondary activation, or right-click for its context menu. Actions depend on the application. Uses the session D-Bus. When Waybar already owns the watcher, Rail joins it as another tray host. |
| `session` | A Session label or a power icon. | Click to run `~/.local/bin/session-menu` by default, or set your own launcher. |

## Workspaces

Rail reads workspace state and switches workspaces through Niri IPC on Niri and
`ext-workspace-v1` on Umbriel 1.1.0 and Hyprland 0.57.2. Click and scroll were
tested in single-monitor sessions. If you connect another monitor,
the compositor controls which monitor gets keyboard focus after a switch.

Rail matches each panel to an output by its connector name. When GTK has no
connector name and the session has a single known output, Rail can use that
output. If you want to run the panel without the workspace strip, omit
`module "workspaces"` from the layout.

- **Niri** keeps its workspace indices for `style "numbers"` and custom labels.
- **Umbriel and Hyprland** use workspace coordinates when the compositor
  supplies them. Otherwise Rail sorts numeric names by value, followed by
  other names. `style "numbers"` and `label INDEX "text"` use the displayed
  order on each output, starting at one.

## Text, icons, and click actions

Rail defaults to text for `sysinfo`, `volume`, `network`, `bluetooth`, and
`session`. Set top-level `icons #true` to use the bundled icons, or set
`icons #true` or `icons #false` in an individual module's `modules` block.
In icon mode, CPU, RAM, and unmuted volume keep their percentages, Wi-Fi keeps
its signal percentage when known, and Bluetooth keeps a nonzero device count.
Privacy indicators and the offline and unavailable network states always use icons.

The five modules with configurable icons also accept `on-click`. Write the
executable and each argument as separate quoted strings, or use `on-click #null`
to disable the primary action. This setting leaves volume scrolling and
right-click mute available.

## Privacy and network badges

![Rail privacy badges for microphone, screen capture, active camera, and unavailable camera, alongside connected, offline, and unavailable network icons](images/rail-privacy-network.png)

- **Privacy.** An amber box marks each active capture type. Multiple icons can
  appear together, and inactive icons disappear. The screen icon includes
  PipeWire video capture. The camera icon reports the separate device check.
  A neutral camera icon with a question mark means the helper could not
  report camera status.
- **Network.** A plain Wi-Fi or Ethernet icon marks a known connection in
  icon mode. A circle slash means Rail confirmed there is no IPv4 or IPv6
  default route. A question mark means Rail could not determine the route
  state. Both badges use the most recent known Wi-Fi or Ethernet type, or
  Ethernet until Rail knows the type.

## Where the visuals come from

- **Rail's bundled assets** are the [symbolic SVGs](../assets/icons/) built
  into Rail. They provide the CPU, memory, volume, network, Bluetooth, session,
  and privacy glyphs, including the status badges.
- **GTK** supplies the panel's desktop theme, symbolic icon colors, and
  standard controls such as the calendar, menus, and divider. Rail supplies
  the privacy badge outlines and backgrounds. GTK also looks up named tray
  icons in the active desktop icon theme.
- **Tray applications** supply their own icon names, image files, or pixel
  data. Rail uses a letter from the label if no icon is available.
