//! Конфигурация: `/etc/xdg/kb-indicator-rs/config.toml` (системный) плюс
//! `~/.config/kb-indicator-rs/config.toml` (пользовательский). Пользовательский
//! переопределяет только указанные в нём ключи, остальные берутся из системного.
//! Читается один раз при запуске: горячей перезагрузки нет, меняйте файл и
//! перезапускайте программу.

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use tracing::{info, warn};

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub font: Font,
    pub icon: Icon,
    pub color: Color,
    pub layout: Layout,
    pub tooltip: Tooltip,
    pub theme_recheck: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Font {
    pub family: String,
    pub style: FontStyle,
    pub path: Option<PathBuf>,
    pub scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FontStyle {
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Icon {
    pub size: u32,
    pub background: Option<(u8, u8, u8)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Color {
    pub mode: ColorMode,
    pub fg: (u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorMode {
    Theme,
    Auto,
    Fixed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub format: String,
    pub aliases: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tooltip {
    pub template: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font: Font {
                family: "DejaVu Sans".into(),
                style: FontStyle::Bold,
                path: None,
                scale: 0.7,
            },
            icon: Icon {
                size: 22,
                background: None,
            },
            color: Color {
                mode: ColorMode::Theme,
                fg: (255, 255, 255),
            },
            layout: Layout {
                format: "{short}".into(),
                aliases: HashMap::new(),
            },
            tooltip: Tooltip {
                template: "Раскладка: {layout}".into(),
            },
            theme_recheck: false,
        }
    }
}

/// Пользовательский слой: все поля необязательны, присутствуют только те ключи,
/// что реально указаны в файле.
#[derive(Default, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    font: Option<FontPatch>,
    icon: Option<IconPatch>,
    color: Option<ColorPatch>,
    layout: Option<LayoutPatch>,
    tooltip: Option<TooltipPatch>,
}

#[derive(Default, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FontPatch {
    family: Option<String>,
    style: Option<String>,
    path: Option<String>,
    scale: Option<f32>,
}

#[derive(Default, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct IconPatch {
    size: Option<u32>,
    background: Option<String>,
}

#[derive(Default, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ColorPatch {
    mode: Option<String>,
    fg: Option<String>,
}

#[derive(Default, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutPatch {
    format: Option<String>,
    aliases: Option<HashMap<String, String>>,
}

#[derive(Default, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TooltipPatch {
    template: Option<String>,
}

fn config_home() -> Option<PathBuf> {
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|p| !p.is_empty())
        .or_else(|| std::env::var("HOME").ok().map(|h| format!("{h}/.config")))?;
    Some(PathBuf::from(base))
}

/// Первый существующий файл из `XDG_CONFIG_DIRS` (по умолчанию `/etc/xdg`).
fn system_path() -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = match std::env::var("XDG_CONFIG_DIRS") {
        Ok(v) => v
            .split(':')
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .collect(),
        Err(_) => Vec::new(),
    };
    let dirs = if dirs.is_empty() {
        vec![PathBuf::from("/etc/xdg")]
    } else {
        dirs
    };
    dirs.into_iter()
        .map(|d| d.join("kb-indicator-rs/config.toml"))
        .find(|p| p.is_file())
}

fn user_path() -> Option<PathBuf> {
    config_home().map(|b| b.join("kb-indicator-rs/config.toml"))
}

pub fn load() -> Config {
    let mut cfg = Config::default();
    if let Some(path) = system_path() {
        match read_patch(&path) {
            Ok(Some((p, t))) => apply(&mut cfg, p, t),
            Ok(None) => {}
            Err(e) => warn!("{}: {:#}", path.display(), e),
        }
    }
    if let Some(path) = user_path() {
        match read_patch(&path) {
            Ok(Some((p, t))) => apply(&mut cfg, p, t),
            Ok(None) => info!("User config not found: {}", path.display()),
            Err(e) => warn!("{}: {:#}", path.display(), e),
        }
    }
    cfg
}

fn read_patch(path: &std::path::Path) -> Result<Option<(Patch, Option<bool>)>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| "не удалось прочитать файл"),
    };
    // BOM появляется, если файл сохранили редактором Windows; TOML его не ест.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut doc: toml::Table = text.parse().with_context(|| "ошибка разбора TOML")?;
    // Корневой ключ, написанный ниже любого заголовка `[секция]`, TOML относит
    // в эту секцию и разбор падает на «unknown field», хотя пользователь имел
    // в виду корень. Достаём его откуда бы он ни оказался.
    let recheck = match take_key(&mut doc, "theme_recheck") {
        Some(toml::Value::Boolean(v)) => Some(v),
        Some(_) => {
            warn!("theme_recheck: ожидается true или false");
            None
        }
        None => None,
    };
    // Опрос темы по таймеру убран, ключ оставлен только ради старых конфигов:
    // неизвестный ключ отбросил бы файл целиком, а так он молча игнорируется.
    let _ = take_key(&mut doc, "theme_refresh_secs");
    let patch: Patch = doc
        .try_into()
        .context("неизвестный ключ или неверный тип значения")?;
    info!("Loaded config from {}", path.display());
    Ok(Some((patch, recheck)))
}

/// Забирает ключ из корня таблицы или из любой вложенной секции.
fn take_key(doc: &mut toml::Table, key: &str) -> Option<toml::Value> {
    let names: Vec<String> = doc.keys().cloned().collect();
    for name in names {
        if let Some(toml::Value::Table(t)) = doc.get_mut(&name) {
            if let Some(v) = t.remove(key) {
                return Some(v);
            }
        }
    }
    doc.remove(key)
}

fn apply(cfg: &mut Config, p: Patch, theme_recheck: Option<bool>) {
    if let Some(v) = theme_recheck {
        cfg.theme_recheck = v;
    }
    if let Some(f) = p.font {
        if let Some(v) = f.family {
            cfg.font.family = v;
        }
        if let Some(v) = f.style {
            match v.trim().to_ascii_lowercase().as_str() {
                "regular" | "normal" => cfg.font.style = FontStyle::Regular,
                "bold" => cfg.font.style = FontStyle::Bold,
                "italic" => cfg.font.style = FontStyle::Italic,
                "bolditalic" | "bold-italic" => cfg.font.style = FontStyle::BoldItalic,
                _ => warn!(
                    "[font] style = {:?}: ожидается regular|bold|italic|bolditalic",
                    v
                ),
            }
        }
        if let Some(v) = f.path {
            cfg.font.path = Some(expand_home(&v)).filter(|p| !p.as_os_str().is_empty());
        }
        if let Some(v) = f.scale {
            if v > 0.0 && v <= 2.0 {
                cfg.font.scale = v;
            } else {
                warn!("[font] scale = {}: ожидается 0 < scale <= 2", v);
            }
        }
    }
    if let Some(i) = p.icon {
        if let Some(v) = i.size {
            if (8..=512).contains(&v) {
                cfg.icon.size = v;
            } else {
                warn!("[icon] size = {} вне диапазона 8..=512", v);
            }
        }
        if let Some(v) = i.background {
            // Неверное значение не должно стирать цвет, заданный системным слоем.
            if v.trim().eq_ignore_ascii_case("transparent") {
                cfg.icon.background = None;
            } else if let Some(rgb) = parse_hex_color(&v) {
                cfg.icon.background = Some(rgb);
            } else {
                warn!(
                    "[icon] background = {:?}: ожидается \"transparent\" или #rrggbb",
                    v
                );
            }
        }
    }
    if let Some(c) = p.color {
        if let Some(v) = c.mode {
            cfg.color.mode = match v.trim().to_ascii_lowercase().as_str() {
                "theme" => ColorMode::Theme,
                "auto" => ColorMode::Auto,
                "fixed" => ColorMode::Fixed,
                other => {
                    warn!("[color] mode = {:?}: ожидается theme|auto|fixed", other);
                    cfg.color.mode
                }
            };
        }
        if let Some(v) = c.fg {
            match parse_hex_color(&v) {
                Some(rgb) => cfg.color.fg = rgb,
                None => warn!("[color] fg = {:?}: ожидается #rrggbb", v),
            }
        }
    }
    if let Some(l) = p.layout {
        if let Some(v) = l.format {
            if v.contains("{short}") || v.contains("{full}") {
                cfg.layout.format = v;
            } else {
                warn!("[layout] format = {:?}: нужен {{short}} или {{full}}", v);
            }
        }
        if let Some(v) = l.aliases {
            cfg.layout.aliases = v;
        }
    }
    if let Some(t) = p.tooltip {
        if let Some(v) = t.template {
            cfg.tooltip.template = v;
        }
    }
}

/// Путь из конфига: `~/…` раскрывается в домашний каталог. Иначе относительный
/// путь указывал бы в каталог запуска, а не туда, где его указали.
fn expand_home(v: &str) -> PathBuf {
    let v = v.trim();
    match v.strip_prefix("~/") {
        Some(rest) => match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(rest),
            None => PathBuf::from(v),
        },
        None => PathBuf::from(v),
    }
}

fn parse_hex_color(v: &str) -> Option<(u8, u8, u8)> {
    let hex = v.trim().strip_prefix('#')?;
    if hex.len() == 3 {
        let mut out = [0u8; 3];
        for (i, c) in hex.chars().enumerate() {
            let d = c.to_digit(16)? as u8;
            out[i] = d * 17;
        }
        return Some((out[0], out[1], out[2]));
    }
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

impl Config {
    /// Алиас по полному имени раскладки или по её короткому имени,
    /// без учёта регистра: в конфиге пишут и `"Russian"`, и `"ru"`.
    fn alias(&self, name: &str) -> Option<String> {
        self.layout
            .aliases
            .get(name)
            .or_else(|| {
                self.layout
                    .aliases
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v)
            })
            .cloned()
    }

    /// Текст индикатора по правилам `[layout]`.
    pub fn layout_text(&self, full: &str, short: impl Fn(&str) -> String) -> String {
        let short_name = match self.alias(full) {
            Some(v) => v,
            None => {
                let computed = short(full);
                self.alias(&computed).unwrap_or(computed)
            }
        };
        self.layout
            .format
            .replace("{short}", &short_name)
            .replace("{full}", full)
    }

    pub fn tooltip_text(&self, full: &str) -> String {
        let short = self.layout_text(full, crate::layout_short_name);
        self.tooltip.template.replace("{layout}", &short)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_patch_keeps_system_values() {
        let mut cfg = Config::default();
        apply(&mut cfg, Patch::default(), None);
        assert_eq!(cfg.font.family, "DejaVu Sans");
        assert_eq!(cfg.icon.size, 22);
        assert!(!cfg.theme_recheck);
    }

    /// Пример config.toml в репозитории должен повторять встроенные значения:
    /// пакет ставит его как .example, и расхождение делало бы документацию ложной.
    #[test]
    fn example_config_matches_defaults() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config.toml");
        let (patch, recheck) = read_patch(&path)
            .expect("пример разбирается")
            .expect("config.toml в корне проекта");
        let mut cfg = Config::default();
        apply(&mut cfg, patch, recheck);
        assert_eq!(cfg, Config::default(), "{}", path.display());
    }

    #[test]
    fn partial_font_section_keeps_family() {
        let mut cfg = Config::default();
        let patch: Patch = toml::from_str("[font]\nscale = 0.5\n").unwrap();
        apply(&mut cfg, patch, None);
        assert_eq!(cfg.font.family, "DejaVu Sans");
        assert_eq!(cfg.font.style, FontStyle::Bold);
        assert_eq!(cfg.font.scale, 0.5);
    }

    #[test]
    fn recheck_key_after_sections_goes_to_root() {
        let dir = std::env::temp_dir().join("kb-indicator-cfg-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[tooltip]\ntemplate = \"x {layout}\"\n\ntheme_recheck = true\n",
        )
        .unwrap();
        let (_, recheck) = read_patch(&path).unwrap().unwrap();
        assert_eq!(recheck, Some(true));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn alias_works_by_short_name_and_case() {
        let mut cfg = Config::default();
        let patch: Patch =
            toml::from_str("[layout]\naliases = { \"us\" = \"EN\", \"russian\" = \"РУ\" }\n")
                .unwrap();
        apply(&mut cfg, patch, None);
        assert_eq!(cfg.layout_text("English (US)", |_| "EN".into()), "EN");
        assert_eq!(cfg.layout_text("Russian", |_| "RU".into()), "РУ");
    }

    #[test]
    fn invalid_background_keeps_system_value() {
        let mut cfg = Config::default();
        cfg.icon.background = Some((1, 2, 3));
        let patch: Patch = toml::from_str("[icon]\nbackground = \"red\"\n").unwrap();
        apply(&mut cfg, patch, None);
        assert_eq!(cfg.icon.background, Some((1, 2, 3)));
    }

    #[test]
    fn recheck_key_inside_font_section_goes_to_root() {
        let dir = std::env::temp_dir().join("kb-indicator-cfg-test2");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[font]\nfamily = \"DejaVu Sans\"\n\ntheme_recheck = true\n",
        )
        .unwrap();
        let (_, recheck) = read_patch(&path).unwrap().unwrap();
        assert_eq!(recheck, Some(true));
        std::fs::remove_file(&path).ok();
    }

    /// Ключ убран вместе с таймером, но старый конфиг не должен отбрасываться.
    #[test]
    fn legacy_theme_refresh_secs_is_ignored() {
        let dir = std::env::temp_dir().join("kb-indicator-cfg-legacy");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "theme_refresh_secs = 10\n[icon]\nsize = 24\n").unwrap();
        let (patch, recheck) = read_patch(&path).expect("старый ключ не мешает").unwrap();
        let mut cfg = Config::default();
        apply(&mut cfg, patch, recheck);
        assert_eq!(cfg.icon.size, 24);
        assert!(!cfg.theme_recheck);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn bom_is_tolerated() {
        let dir = std::env::temp_dir().join("kb-indicator-cfg-bom");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "\u{feff}[icon]\nsize = 24\n").unwrap();
        let (_, _) = read_patch(&path).expect("BOM не мешает разбору").unwrap();
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn short_hex_color_and_bad_color() {
        let mut cfg = Config::default();
        let patch: Patch = toml::from_str("[color]\nfg = \"#0a0\"\n").unwrap();
        apply(&mut cfg, patch, None);
        assert_eq!(cfg.color.fg, (0, 0xaa, 0));
    }

    #[test]
    fn unknown_key_is_an_error() {
        assert!(toml::from_str::<Patch>("[font]\nnope = 1\n").is_err());
    }

    #[test]
    fn color_modes_and_bad_values() {
        let mut cfg = Config::default();
        let patch: Patch = toml::from_str(
            "[color]\nmode = \"fixed\"\nfg = \"#102030\"\n[icon]\nbackground = \"transparent\"\n",
        )
        .unwrap();
        apply(&mut cfg, patch, None);
        assert_eq!(cfg.color.mode, ColorMode::Fixed);
        assert_eq!(cfg.color.fg, (0x10, 0x20, 0x30));
        assert!(cfg.icon.background.is_none());

        let mut cfg = Config::default();
        let patch: Patch = toml::from_str("[icon]\nbackground = \"red\"\n").unwrap();
        apply(&mut cfg, patch, None);
        assert!(cfg.icon.background.is_none());
    }

    #[test]
    fn layout_format_and_alias() {
        let mut cfg = Config::default();
        let patch: Patch = toml::from_str(
            "[layout]\nformat = \"{short}/{full}\"\naliases = { \"us\" = \"EN\" }\n",
        )
        .unwrap();
        apply(&mut cfg, patch, None);
        assert_eq!(cfg.layout_text("us", |s| s.to_uppercase()), "EN/us");
        assert_eq!(cfg.tooltip_text("us"), "Раскладка: EN/us");
    }
}
