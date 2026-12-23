# Changelog

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the project follows [Semantic Versioning](https://semver.org/).

English | [Русский](CHANGELOG.ru.md)

## [Unreleased]

## [0.1.11] - 2026-12-23

### Fixed

- The initial placeholder `…` is kept as the short layout name instead of
  being filtered to an empty string.

## [0.1.10] - 2026-12-22

### Added

- Reconnect to the compositor after a Wayland disconnect (labwc/sway restart):
  the blocking listener retries with a 1→60 s backoff, reset after more than
  30 s of healthy work. The tray keeps the last known layout while disconnected
  and updates on the first `Keymap`/`Modifiers` after reconnect.
- CI verifies the declared MSRV (1.88) along with stable.

### Changed

- The initial pre-keymap placeholder is `…` instead of stating `English (US)`.

## [0.1.9] - 2026-12-21

### Added

- After a `Keymap` event the group-0/default layout of the new keymap is
  published immediately; `publish_layout` is shared by `Keymap` and
  `Modifiers`.
- Theme watch health errors are reported to stderr via
  `tray_common::watch::spawn_with_health`.

### Changed

- `tray-common 0.1.3` from crates.io.
- README and `docs/DESIGN.md` describe the immediate `Keymap` layout update.

## [0.1.8] - 2026-12-20

### Changed

- `tray-common 0.1.2` from crates.io: safer lock-file opening, current-user
  panel detection with swaybar preference, and text colour chosen by the
  greater WCAG contrast.
- README and `docs/DESIGN.md` describe the contrast-based colour fallback.

## [0.1.7] - 2026-12-20

### Changed

- The default tray tooltip is now English (`Layout: {layout}`) instead of
  Russian; it is still configurable with `tooltip.template`.
- README and `docs/DESIGN.md` document that layout updates rely on wlroots
  broadcasting `wl_keyboard.keymap`/`modifiers` without focus, and describe
  the initial group-0 limitation, keymap reloads and `layoutScope=window`.

## [0.1.6] - 2026-12-10

### Changed

- `tray-common 0.1.1` from crates.io. The release fixes the package contents
  of the shared crate; there are no functional changes in the indicator.

## [0.1.5] - 2026-12-09

### Changed

- Theme/QSS/palette parsing, panel and theme colour selection, XDG paths, the
  inotify hook, single-instance `flock` and locale detection now come from the
  shared `tray-common` crate instead of local copies. The icon colour and the
  watched directories are unchanged; `--help` still matches 0.1.4 in Russian
  and English locales.
- XDG data lookup now falls back to `$XDG_DATA_HOME` (`~/.local/share`) when
  the variable is unset, and includes the default `/usr/local/share` in
  addition to `$XDG_DATA_DIRS` and `/usr/share`.

### Removed

- `src/theme_watch.rs` and the local theme, QSS, locale and lock code.
- The direct `libc` dependency: `flock` moved to `tray-common`.

### Build

- `tray-common 0.1.0` comes from crates.io; `Cargo.lock` records its source
  and checksum. The AUR build fetches it with Cargo, so no separate
  `tray-common` package is needed.

## [0.1.4] - 2026-12-02

### Added

- The theme is updated on events: an inotify hook watches the LXQt, Waybar and
  swaybar theme files, and `SIGHUP` re-reads the theme manually. The icon is
  redrawn only if the colour actually changed.
- `theme_recheck` (off by default) — re-read the panel theme before every
  layout update.
- `docs/DESIGN.md` — why the program is built this way (events, icon, colour,
  config layers, font lookup).

### Changed

- The panel theme is no longer polled: the timer and `theme_refresh_secs` are
  gone, so there is no delay and no idle wake-up.
- README: described the theme hook and the `theme_recheck` key, added the AUR
  package section.

### Removed

- `theme_refresh_secs`: an old config with the key is not rejected — it is
  accepted and ignored.

## [0.1.3] - 2026-11-28

### Changed

- `config.toml`: comments are now in English, shortened, with links to
  `README.md` and `README.ru.md`; key descriptions live in the READMEs.

## [0.1.2] - 2026-11-28

### Added

- English `README.md` and `CHANGELOG.md` are now the primary documentation;
  the Russian versions are kept as `README.ru.md` and `CHANGELOG.ru.md`.
- `--help` is localized: Russian for Russian locales (`LANGUAGE`, `LC_ALL`,
  `LC_MESSAGES`, `LANG`), English otherwise.

## [0.1.1] - 2026-11-27

### Fixed

- `kb-indicator-rs.desktop`: `Exec=kb-indicator-rs` instead of the absolute
  `/usr/local/bin/kb-indicator-rs` — autostart from the package works when
  the binary is installed into `/usr/bin`.
- The text-fitting test picks any system font and is skipped with a message
  only in an environment without fonts (build chroot) instead of failing.

## [0.1.0] - 2026-11-26

### Changed

- Font lookup by `font.family`/`font.style` now starts with `fc-match`
  (fontconfig, answers from cache); fontdb remains a fallback when `fc-match`
  is unavailable. Startup is faster: ~4 s → ~0.1 s, because fontdb used to
  parse every system font on each start.

### Fixed

- `theme_refresh_secs` written after any `[section]` heading, not only after
  `[tooltip]`, no longer breaks parsing: the key is extracted from any section.
- Long icon text (`layout.format` with `{full}`, custom aliases) is scaled
  down by width instead of being clipped at the edge.
- A config file with a UTF-8 BOM at the start is parsed normally.
- `layout.aliases` did not work for keys like `"us"`: the xkb layout name is
  `"English (US)"`. The alias is now looked up by full name, by short name
  (`"EN"`), and case-insensitively.
- An invalid `icon.background` value no longer resets the color set by the
  system file.
- `font.scale = 0` is rejected: it used to make the icon text invisible.
- The system config is looked up as the first existing file from
  `XDG_CONFIG_DIRS`, not as the first directory of the variable.
- `font.path` understands `~/`.
- QSS parsing no longer corrupts non-ASCII characters outside comments.

### Added

- Keyboard layout indicator in the system tray (StatusNotifier) for Wayland.
- Indicator color from the active LXQt theme (QSS and palette), with a
  contrast-based fallback to the panel background (LXQt, Waybar, swaybar).
- Periodic re-reading of the panel theme.
- Duplicate protection: `flock` on `$XDG_RUNTIME_DIR/kb-indicator-rs.lock`;
  a second instance exits with the owner's pid.
- `--help` flag with a short help and config paths.
- `--version`/`-V` flag: prints the program name and version from `Cargo.toml`.
- `font.path` trims surrounding whitespace.
- Config colors accept the short `#rgb` form.
- `config.toml`: system `/etc/xdg/kb-indicator-rs/config.toml` plus user
  `~/.config/kb-indicator-rs/config.toml`. The user file overrides only the
  keys it specifies; an unknown key produces a warning and does not prevent
  startup.
- Font settings: `family`, `style` (regular/bold/italic/bolditalic), `path`
  (explicit font file, takes precedence over lookup) and `scale` — a fraction
  of the icon size. Family/style lookup uses fontdb.
- Icon settings: `size` (8..512 px) and `background` (`transparent` or
  `#rrggbb`).
- Color settings: `mode` — `theme` (from the panel theme), `auto`
  (black/white by background contrast) or `fixed` (`fg`).
- Indicator text format `layout.format` (`{short}`, `{full}`) and short-name
  replacements `layout.aliases`.
- Tooltip template `tooltip.template` (`{layout}`).
- Panel theme refresh interval `theme_refresh_secs` (default 10 seconds,
  0 disables).
- Commented example config `config.toml`.
