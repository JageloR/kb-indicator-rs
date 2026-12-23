# kb-indicator-rs

Keyboard layout indicator in the system tray (StatusNotifierItem) for LXQt /
labwc on Wayland, written in Rust.

English | [Русский](README.ru.md)

Documentation: this page is the primary one; the Russian version is
[README.ru.md](README.ru.md). `--help` is localized: Russian for Russian
locales, English otherwise. The default tray tooltip is English
(`Layout: {layout}`) and can be changed with `tooltip.template`. The design decisions and the reasons behind
them are described in [docs/DESIGN.md](docs/DESIGN.md).

## Features

- Shows the current layout (RU / EN / UA, etc.) as a short text icon in the
  tray.
- The text color follows the actual panel background: dark on light themes,
  light on dark.

## Requirements

- Rust 1.88+ (`rust-version` in `Cargo.toml`); building needs only the
  toolchain.
- `tray-common 0.1.3` is fetched from crates.io by Cargo; no separate system
  package is needed.
- A Wayland session with `wl_seat`/`wl_keyboard` and StatusNotifier
  (tray host: `lxqt-panel`, `waybar`, etc.).
- Libraries: `libxkbcommon` (with Wayland support), `libwayland-client`
  (`wayland` package on Arch), fontconfig (`fc-match`); fontdb is a fallback
  font lookup mechanism, not a separate system library.
- Default font: DejaVu Sans — `ttf-dejavu` (Arch) or `fonts-dejavu-core`
  (Debian/Ubuntu).

## Screenshot

![Keyboard layout indicator in the system tray](docs/screenshot.png)

In the center is the current layout indicator (`RU`); its color is inherited
from the panel theme. The icons to the left and right are neighboring panel
items.

## Limitations

- Wayland only: X11 sessions are not supported (`wl_seat`/`wl_keyboard`).
- Keyboard-layout updates rely on wlroots behaviour: `labwc` and `sway` send
  `wl_keyboard.keymap`/`modifiers` to a connected keyboard even when no surface
  has focus. This is an implementation choice of the compositor, not a Wayland
  protocol guarantee; GNOME/Mutter and other compositors that deliver input
  state only to focused surfaces need a compositor-specific backend.
- The icon appears only when the panel provides a StatusNotifier host.
- `kb-indicator-rs.desktop` contains `OnlyShowIn=LXQt;`, so XDG autostart is
  intended for LXQt; on labwc/Waybar, start the program from the compositor
  config.
- Theme colors are read for LXQt (QSS and palette), Waybar and swaybar; other
  panels can use `color.mode = "auto"` or `"fixed"`.
- Layout names come from xkb; for unknown layouts the short name is the first
  two letters, overridable via `layout.aliases`. With
  `<layoutScope>window</layoutScope>` in labwc the indicator follows the focused
  window's layout; with the default desktop scope it follows the session-wide
  layout. A `keymap` reload or a reordered layout list is handled when the
  compositor broadcasts the new `keymap`: the xkb state is recreated from it
  and the group-0/default layout is reported immediately, before the first
  `Modifiers` event.
- When the Wayland connection is lost (for example during a labwc/sway
  restart), the listener reconnects with a 1→60 s backoff instead of exiting.
  While disconnected the tray shows the last known layout; until the first
  keymap it shows `…`. The first `Keymap` after reconnect publishes group 0
  immediately.
- The config is read once at startup; the panel theme is re-read on file
  changes (inotify) and on `SIGHUP`.

## How the indicator color is chosen

The indicator color is inherited from the active LXQt theme (the panel draws
its labels with it) rather than picked "by contrast to the background". The
source is the theme's `lxqt-panel.qss`, in this order of precedence:

1. `color` in the `Plugin > QToolButton` rule — the text color of plugin
   buttons (tray/icons);
2. `color` in the general `LXQtPanel { … }` rule;
3. `color` in `LXQtPanel #BackgroundWidget { … }`;
4. the theme palette's `window_text_color` (WindowText).

`palette(...)` tokens (e.g. `palette(window)`) are resolved from the theme
palette.

The active theme is the `theme=<Name>` key in the `[General]` section of
`~/.config/lxqt/lxqt.conf`. The theme itself is looked up in XDG data
directories: `$XDG_DATA_HOME/lxqt/themes/<Name>/`, each
`$XDG_DATA_DIRS/lxqt/themes/<Name>/`, then `/usr/local/share` and
`/usr/share` (same order as `LXQtThemeData::findTheme` in liblxqt).

> If the font color cannot be determined, a fallback is used: the panel
> background (`background-color` from `[panel1]` in `panel.conf`, then the
> `window_color` palette) and a black/white indicator chosen by contrast to
> it.

The theme is watched, not polled: a change to `lxqt.conf`, the panel QSS, the
palette, `waybar/style.css` or `sway/bar` triggers a re-read, and the icon is
redrawn only if the color actually changed. `SIGHUP` re-reads the theme
manually:

```bash
kill -HUP "$(pidof kb-indicator-rs)"
```

`theme_recheck = true` additionally re-reads the theme before every layout
update, for setups where the hook cannot see the theme files.

## Single instance

The program holds a `flock` on `$XDG_RUNTIME_DIR/kb-indicator-rs.lock`
(without the variable — `<tmp>/kb-indicator-rs-<uid>.lock`). If the lock is
busy, a second instance logs the owner's pid and exits immediately, so a
manual start on top of autostart does not produce two icons. The kernel
releases the lock when the process exits, so stale lock files do not exist.
If the lock file is unavailable, the program runs without duplicate
protection and warns about it.

`kb-indicator-rs --help` prints a short help.

## Configuration

Settings are read from two TOML files:

1. `/etc/xdg/kb-indicator-rs/config.toml` — system defaults (or the first
   existing file from `XDG_CONFIG_DIRS`);
2. `~/.config/kb-indicator-rs/config.toml` — user settings. Specify only the
   keys you change; the rest are inherited from the system file; nested
   sections (`[font]`, `[icon]`, etc.) are merged per key.

The font is looked up as follows: `font.path`, then `fc-match` by
`font.family` and `font.style` (fontconfig, fast), then a full scan via
fontdb. If the requested family is missing, fontconfig substitutes the
closest font — the log shows the path of the file actually loaded.

See `config.toml` in the repository for a commented example (comments in
English; key descriptions are in this README and in `README.ru.md`). An
unknown key or a wrong value type makes the whole file ignored (a warning is
logged); the program continues with the remaining layers and defaults. The
config is read once at startup: restart the program after editing. The old
`theme_refresh_secs` key is accepted but ignored — the timer was removed, and
the key is not treated as unknown so that an old config is not rejected.

Keys:

| Key | Default | Meaning |
|-----|---------|---------|
| `theme_recheck` | `false` | Re-read the panel theme before every layout update; otherwise the theme is refreshed by the file hook and `SIGHUP`. |
| `font.family` | `"DejaVu Sans"` | Font family (fc-match, fontdb fallback). |
| `font.style` | `"bold"` | `regular`, `bold`, `italic`, `bolditalic`. |
| `font.path` | — | Explicit `.ttf/.otf` (may start with `~/`); takes precedence over `family`. |
| `font.scale` | `0.7` | Font size as a fraction of icon size, `0 < scale <= 2`. |
| `icon.size` | `22` | Icon side, px (8..512). |
| `icon.background` | `"transparent"` | `"transparent"`, `"#rrggbb"` or `"#rgb"`. |
| `color.mode` | `"theme"` | `theme` — color from the panel theme, `auto` — black/white by background contrast, `fixed` — the `fg` color. |
| `color.fg` | `"#ffffff"` | Text color for `mode = "fixed"` (`#rrggbb` or `#rgb`). |
| `layout.format` | `"{short}"` | Text template: `{short}` — short name, `{full}` — xkb name. |
| `layout.aliases` | — | Replacement table: key is the layout name (`"Russian"`, `"English (US)"`) or its short name (`"RU"`); case-insensitive. |
| `tooltip.template` | `"Layout: {layout}"` | Tooltip; `{layout}` — the text from `layout.format`. |

## Building

```bash
cargo build --release
```

## Installation

```bash
sudo install -Dm755 target/release/kb-indicator-rs /usr/local/bin/kb-indicator-rs
sudo install -Dm644 config.toml /etc/xdg/kb-indicator-rs/config.toml.example
sudo install -Dm644 kb-indicator-rs.desktop /usr/local/share/applications/
```

The file is installed as an example, not as a live config: the built-in
values already match it. Copy only the keys you change into
`~/.config/kb-indicator-rs/config.toml`.

You can also run it directly from `target/release/`. For autostart, copy
`kb-indicator-rs.desktop` to `~/.config/autostart/` or create your own with
the same fields.

## AUR package

```bash
yay -S kb-indicator-rs
```

The package installs the binary to `/usr/bin`, autostart to
`/etc/xdg/autostart/kb-indicator-rs.desktop` and the config example to
`/etc/xdg/kb-indicator-rs/config.toml.example`. The package does not create
`config.toml` itself: the built-in values match the example, and a user config
in `~/.config/kb-indicator-rs/config.toml` overrides only the keys it sets.
`README.md`, `README.ru.md`, `CHANGELOG.md`, `CHANGELOG.ru.md` and `DESIGN.md`
are installed under `/usr/share/doc/kb-indicator-rs/`. The build fetches
`tray-common` from crates.io via Cargo; it is not an AUR dependency.

## Running

```bash
kb-indicator-rs
kb-indicator-rs --version
kb-indicator-rs --help
```

## Code layout

* `src/main.rs` — `ksni` tray, `wl_seat`/`wl_keyboard` + xkbcommon, icon
  rendering.
* `src/config.rs` — reading and merging `config.toml` (XDG), value validation.
* `tray-common` — shared QSS/palette parsing, panel and theme colour choice,
  XDG paths, inotify hook, single-instance `flock` and locale detection. The
  same crate is used by `tray-idle-inhibitor`.

## What has been verified

* `cargo test` — 17 tests (config merging, the example config matching the
  defaults, the legacy `theme_refresh_secs` key being ignored, layout aliases,
  colours, BOM, fitting long text into the icon, reconnect backoff, placeholder
  rendering).
* `tray-common` — 40 unit tests for QSS/palette parsing, theme colour
  precedence, XDG paths, the inotify hook, `flock` and locale detection.
* `cargo clippy --all-targets -- -D warnings` — no warnings,
  `cargo fmt --check` — clean.
* `--help` of the 0.1.4 and 0.1.5 binaries matched in four locales.
* The 0.1.4 theme code and the new `tray-common` implementation were compared
  on synthetic LXQt themes: icon colour, panel background and watched
  directories matched.
* The tray icon and active-theme colour were verified in a live LXQt session
  (`docs/screenshot.png`).

## AI assistance

The code and project structure were created with **DeepSeek V4.1 Flash**;
the documentation and the publication plan — with **GigaChat 3.5 MoA**. All
generated code was verified by running, covered by tests (`cargo test`),
formatted (`cargo fmt`) and is maintained manually.
