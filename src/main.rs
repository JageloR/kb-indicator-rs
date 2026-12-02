mod config;
mod theme_watch;

use ab_glyph::{FontArc, PxScale};
use anyhow::{Context, Result};
use config::{ColorMode, Config, FontStyle};
use image::{ImageBuffer, Rgba, RgbaImage};
use imageproc::drawing::{draw_text_mut, text_size};
use ksni::{Tray, TrayMethods};
use std::sync::OnceLock;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use wayland_client::{
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_keyboard, wl_registry, wl_seat},
    Connection, Dispatch, QueueHandle, WEnum,
};
use xkbcommon::xkb;

const DEFAULT_LAYOUT: &str = "English (US)";

const USAGE_RU: &str = "\
kb-indicator-rs — индикатор раскладки клавиатуры в системном трее (Wayland)

Использование:
  kb-indicator-rs [ОПЦИИ]

Опции:
  -h, --help      показать эту справку
  -V, --version   показать версию

Конфиг (читается при запуске):
  /etc/xdg/kb-indicator-rs/config.toml   — системный (первый из XDG_CONFIG_DIRS)
  ~/.config/kb-indicator-rs/config.toml  — пользовательский, перекрывает системный

Второй экземпляр не запускается: программа держит блокировку
  $XDG_RUNTIME_DIR/kb-indicator-rs.lock и при занятости сразу выходит.
";

const USAGE_EN: &str = "\
kb-indicator-rs — keyboard layout indicator in the system tray (Wayland)

Usage:
  kb-indicator-rs [OPTIONS]

Options:
  -h, --help      show this help
  -V, --version   show version

Config (read at startup):
  /etc/xdg/kb-indicator-rs/config.toml   — system-wide (first existing in XDG_CONFIG_DIRS)
  ~/.config/kb-indicator-rs/config.toml  — user config, overrides the system one

Only one instance runs: the program holds a lock on
  $XDG_RUNTIME_DIR/kb-indicator-rs.lock and exits immediately if it is busy.
";

/// Справка на языке локали: русская только для русской локали, иначе английская.
fn usage_text() -> &'static str {
    if help_is_russian() {
        USAGE_RU
    } else {
        USAGE_EN
    }
}

fn help_is_russian() -> bool {
    ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|value| !value.trim().is_empty())
        .is_some_and(|value| is_russian_locale(&value))
}

/// Первый тег локали: `ru_RU.UTF-8` или `ru:en` → русский.
fn is_russian_locale(value: &str) -> bool {
    let first = value.split(':').next().unwrap_or("").trim();
    let tag = first
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    tag == "ru" || tag.starts_with("ru_") || tag.starts_with("ru-")
}

/// Оттенок текста подбирается под фактический фон панели: собственная заливка
/// иконки не рисуется, сквозь прозрачные пиксели виден фон самой панели.
const FG_ON_LIGHT: Rgba<u8> = Rgba([24, 24, 24, 255]);
const FG_ON_DARK: Rgba<u8> = Rgba([255, 255, 255, 255]);

/// Селектор, чьё правило `background`/`background-color` описывает фон панели.
const PANEL_SELECTORS: &[&str] = &["window#waybar", "window.background", "*"];

fn layout_short_name(name: &str) -> String {
    let n = name.to_lowercase();

    // Прямое соответствие кодов
    match n.as_str() {
        "us" | "en" => return "EN".into(),
        "ru" => return "RU".into(),
        "ua" | "uk" => return "UA".into(),
        "de" => return "DE".into(),
        "fr" => return "FR".into(),
        _ => {}
    }

    // Полные имена из xkbcommon
    if n.contains("russian") {
        return "RU".into();
    }
    if n.contains("ukrainian") {
        return "UA".into();
    }
    if n.contains("english") && n.contains("gb") {
        return "GB".into();
    }
    if n.contains("english") {
        return "EN".into();
    }
    if n.contains("german") {
        return "DE".into();
    }
    if n.contains("french") {
        return "FR".into();
    }

    // Fallback: первые две буквы в верхнем регистре
    name.chars()
        .filter(|c| c.is_alphabetic())
        .take(2)
        .collect::<String>()
        .to_uppercase()
}

fn font_from_file(path: &std::path::Path) -> Option<FontArc> {
    match std::fs::read(path) {
        Ok(data) => match FontArc::try_from_vec(data) {
            Ok(f) => {
                info!("Loaded font from {}", path.display());
                Some(f)
            }
            Err(e) => {
                warn!("{}: не удалось разобрать шрифт: {}", path.display(), e);
                None
            }
        },
        Err(e) => {
            warn!("{}: не удалось прочитать шрифт: {}", path.display(), e);
            None
        }
    }
}

/// Файл шрифта через `fc-match`: fontconfig отвечает из своего кэша за
/// миллисекунды, тогда как fontdb разбирает все шрифты системы несколько секунд.
/// Если семейства нет, fontconfig подставит ближайший шрифт.
fn fc_match(font: &config::Font) -> Option<std::path::PathBuf> {
    let mut pattern = font.family.clone();
    if matches!(font.style, FontStyle::Bold | FontStyle::BoldItalic) {
        pattern.push_str(":weight=bold");
    }
    if matches!(font.style, FontStyle::Italic | FontStyle::BoldItalic) {
        pattern.push_str(":slant=italic");
    }
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}"])
        .arg(&pattern)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if path.is_empty() {
        return None;
    }
    Some(std::path::PathBuf::from(path))
}

/// Шрифт из конфига: явный `font.path`, иначе `fc-match` по `family` + `style`,
/// и только затем полный поиск через fontdb (медленный). Если ничего не
/// нашлось — шрифт без глифов, иконка будет пустой.
fn load_font(font: &config::Font) -> Option<FontArc> {
    if let Some(path) = &font.path {
        if let Some(f) = font_from_file(path) {
            return Some(f);
        }
    }

    if let Some(path) = fc_match(font) {
        if let Some(f) = font_from_file(&path) {
            return Some(f);
        }
    }

    let (weight, style) = match font.style {
        FontStyle::Regular => (fontdb::Weight::NORMAL, fontdb::Style::Normal),
        FontStyle::Bold => (fontdb::Weight::BOLD, fontdb::Style::Normal),
        FontStyle::Italic => (fontdb::Weight::NORMAL, fontdb::Style::Italic),
        FontStyle::BoldItalic => (fontdb::Weight::BOLD, fontdb::Style::Italic),
    };
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let families = [fontdb::Family::Name(&font.family)];
    let query = fontdb::Query {
        families: &families,
        weight,
        stretch: fontdb::Stretch::Normal,
        style,
    };
    let id = db.query(&query)?;
    let loaded = db
        .with_face_data(id, |data, _index| FontArc::try_from_vec(data.to_vec()).ok())
        .flatten();
    match &loaded {
        Some(_) => info!(
            "Loaded font {:?} ({:?}) via fontdb",
            font.family, font.style
        ),
        None => warn!("Шрифт {:?} ({:?}) не найден", font.family, font.style),
    }
    loaded
}

/// Иконка рисуется в том же (`current_thread`) потоке, поэтому шрифт кэшируется
/// в статике, как и раньше; конфиг читается один раз при запуске.
fn cached_font(cfg: &Config) -> Option<&'static FontArc> {
    static FONT: OnceLock<Option<FontArc>> = OnceLock::new();
    FONT.get_or_init(|| load_font(&cfg.font)).as_ref()
}

/// Полностью прозрачный фон: панель рисует свой фон сама, иконка не накрывает его.
fn transparent_icon(size: u32) -> RgbaImage {
    ImageBuffer::from_pixel(size, size, Rgba([0, 0, 0, 0]))
}

/// Размер шрифта с поправкой на ширину: длинный текст (`layout.format` с
/// `{full}`, свои алиасы) иначе вылезает за иконку и обрезается.
fn fitted_scale(size: u32, base: f32, text: &str, font: &FontArc) -> PxScale {
    let scale = PxScale::from(size as f32 * base);
    let (w, h) = text_size(scale, font, text);
    let limit = size as f32 * 0.98;
    let biggest = (w as f32).max(h as f32);
    if biggest == 0.0 || biggest <= limit {
        return scale;
    }
    PxScale::from(scale.x * limit / biggest)
}

fn generate_icon(text: &str, fg: Rgba<u8>, cfg: &Config) -> RgbaImage {
    let size = cfg.icon.size;
    let mut img = match cfg.icon.background {
        Some((r, g, b)) => ImageBuffer::from_pixel(size, size, Rgba([r, g, b, 255])),
        None => transparent_icon(size),
    };
    if let Some(font) = cached_font(cfg) {
        let scale = fitted_scale(size, cfg.font.scale, text, font);
        let (w, h) = text_size(scale, font, text);
        let x = ((size as i32) - (w as i32)) / 2;
        let y = ((size as i32) - (h as i32)) / 2;
        draw_text_mut(&mut img, fg, x, y, scale, font, text);
    }
    img
}

/// Относительная яркость по sRGB (WCAG 2.1), 0.0 — чёрный, 1.0 — белый.
fn luminance(r: u8, g: u8, b: u8) -> f32 {
    let ch = |v: u8| {
        let s = v as f32 / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b)
}

fn parse_color(raw: &str) -> Option<(u8, u8, u8)> {
    let v = raw.trim().to_ascii_lowercase();
    if v == "transparent" || v == "inherit" || v == "inherit !important" {
        return None;
    }
    let v = v.trim_end_matches("!important").trim();
    if let Some(hex) = v.strip_prefix('#') {
        let digits: String = hex.chars().take(6).collect();
        if digits.len() == 3 {
            let mut out = [0u8; 3];
            for (i, c) in hex.chars().take(3).enumerate() {
                let d = c.to_digit(16)? as u8;
                out[i] = d * 17;
            }
            return Some((out[0], out[1], out[2]));
        }
        if digits.len() == 6 {
            let r = u8::from_str_radix(&digits[0..2], 16).ok()?;
            let g = u8::from_str_radix(&digits[2..4], 16).ok()?;
            let b = u8::from_str_radix(&digits[4..6], 16).ok()?;
            return Some((r, g, b));
        }
    }
    if let Some(args) = v.strip_prefix("rgba(").or_else(|| v.strip_prefix("rgb(")) {
        let nums: Vec<u8> = args
            .trim_end_matches(')')
            .split(',')
            .filter_map(|p| {
                p.trim()
                    .parse::<f32>()
                    .ok()
                    .map(|f| f.clamp(0.0, 255.0) as u8)
            })
            .collect();
        if nums.len() >= 3 {
            return Some((nums[0], nums[1], nums[2]));
        }
    }
    if v.starts_with("url(") || v.starts_with("linear-gradient") {
        return None;
    }
    None
}

fn config_path(rel: &str) -> std::path::PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|p| !p.is_empty())
        .or_else(|| std::env::var("HOME").ok().map(|h| format!("{h}/.config")))
        .unwrap_or_default();
    std::path::PathBuf::from(base).join(rel)
}

/// Убирает комментарии `/* ... */` и построчные `// ...` из CSS.
fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let bytes = css.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"/*") {
            match css[i + 2..].find("*/") {
                Some(end) => i += 2 + end + 2,
                None => break,
            }
        } else if bytes[i..].starts_with(b"//") {
            match css[i..].find('\n') {
                Some(end) => i += end,
                None => break,
            }
        } else {
            // Копируем целый символ: `bytes[i] as char` рвёт не-ASCII (UTF-8).
            let c = css[i..].chars().next().expect("i на границе символа");
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// Достаёт значение фонового цвета из первого подходящего правила CSS.
fn background_from_css(css: &str) -> Option<(u8, u8, u8)> {
    let clean = strip_css_comments(css);
    for selector in PANEL_SELECTORS {
        let mut rest = clean.as_str();
        while let Some(pos) = rest.find(selector) {
            let after = &rest[pos + selector.len()..];
            let Some(brace) = after.find('{') else {
                break;
            };
            // Селектор должен относиться именно к этому правилу, а не быть
            // началом более длинного (например `window#waybar.hidden`).
            let tail = &after[..brace];
            if !tail.contains(',') && !tail.trim().is_empty() && !tail.trim_start().starts_with(',')
            {
                rest = after;
                continue;
            }
            let Some(end) = after[brace..].find('}') else {
                break;
            };
            let body = &after[brace + 1..brace + end];
            for decl in body.split(';') {
                let Some((prop, value)) = decl.split_once(':') else {
                    continue;
                };
                let prop = prop.trim();
                if prop == "background" || prop == "background-color" {
                    if let Some(rgb) = parse_color(value) {
                        return Some(rgb);
                    }
                }
            }
            rest = &after[brace + end..];
        }
    }
    None
}

/// Разбирает строку вида `@Variant(\0\0\0\x43\0\xff\xff\0\0...)`, которую
/// LXQt пишет в panel.conf для background-color (сериализованный QColor).
fn parse_qt_variant_color(raw: &str) -> Option<(u8, u8, u8)> {
    let v = raw.trim();
    if !v.starts_with("@Variant(") {
        return None;
    }
    let inner = v.strip_prefix("@Variant(")?.strip_suffix(')')?;
    let mut bytes: Vec<u8> = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            bytes.push(c as u8);
            continue;
        }
        match chars.next()? {
            '0' => bytes.push(0),
            'x' => {
                let hi = chars.next()?.to_digit(16)?;
                let lo = chars.next()?.to_digit(16)?;
                bytes.push((hi * 16 + lo) as u8);
            }
            'n' => bytes.push(b'\n'),
            't' => bytes.push(b'\t'),
            '\\' => bytes.push(b'\\'),
            other => bytes.push(other as u8),
        }
    }
    // Формат в QSettings (@Variant из QDataStream Qt_4_0, big-endian):
    //   байты [0..4):  тип QVariant (0x43 == QMetaType::QColor)
    //   байт   [4]:    ColorSpec (0=Invalid, 1=Rgb)
    //   байты  [5..6): alpha, [7..8): red, [9..10): green,
    //   [11..12): blue, [13..14): pad   (все uint16 BE)
    //
    // LXQt пишет Invalid (cspec=0), когда фон НЕ задан/сброшен; такой QColor
    // панель игнорирует (mBackgroundColor.isValid() == false) и рисует тему
    // по умолчанию. Признавать цветом можно только сплошной Rgb (cspec=1).
    if bytes.len() < 13 || bytes[3] != 0x43 || bytes[4] != 1 {
        return None;
    }
    let ch16 = |off: usize| -> u16 { u16::from_be_bytes([bytes[off], bytes[off + 1]]) };
    let (a, r, g, b) = (ch16(5), ch16(7), ch16(9), ch16(11));
    if a != 65535 {
        return None;
    }
    let to8 = |v: u16| (v / 257) as u8;
    let rgb = (to8(r), to8(g), to8(b));
    // debug, а не info: функция вызывается при каждом опросе фона (каждые 2 с).
    debug!("LXQt QColor decoded: rgb{:?}", rgb);
    Some(rgb)
}

/// Читает значение ключа `key` из INI-секции `section` в файле `path`.
fn ini_value(path: &std::path::Path, section: &str, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line[1..line.len() - 1].trim() == section;
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == key {
                let v = v.trim();
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Любая (в т.ч. цветная) строка панели LXQt: QColor-вариант или обычный цвет.
fn parse_lxqt_color(raw: &str) -> Option<(u8, u8, u8)> {
    parse_qt_variant_color(raw).or_else(|| parse_color(raw))
}

/// Определяет путь к QSS-файлу темы панели. Активная тема задана в
/// `~/.config/lxqt/lxqt.conf` (`theme=<Имя>`), сама тема лежит в каталогах
/// данных XDG (порядок как в `LXQtThemeData::findTheme` из liblxqt):
/// `lxqt/themes/<Имя>/lxqt-panel.qss`. Панель применяет этот QSS по ключу
/// `lxqt-panel`.
fn lxqt_theme_panel_qss() -> Option<std::path::PathBuf> {
    let theme = ini_value(&config_path("lxqt/lxqt.conf"), "General", "theme")?;
    let theme = theme.trim();
    if theme.is_empty() {
        return None;
    }
    let rel = std::path::Path::new("lxqt/themes")
        .join(theme)
        .join("lxqt-panel.qss");
    for dir in xdg_data_dirs() {
        let p = dir.join(&rel);
        if p.is_file() {
            debug!("LXQt theme panel qss: {}", p.display());
            return Some(p);
        }
    }
    None
}

/// Список каталогов данных XDG в порядке приоритета, включая XDG_DATA_HOME.
fn xdg_data_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(h) = std::env::var("XDG_DATA_HOME") {
        if !h.is_empty() {
            dirs.push(std::path::PathBuf::from(h));
        }
    }
    if let Ok(raw) = std::env::var("XDG_DATA_DIRS") {
        for d in raw.split(':').filter(|p| !p.is_empty()) {
            dirs.push(std::path::PathBuf::from(d));
        }
    }
    if !dirs
        .iter()
        .any(|d| d == &std::path::PathBuf::from("/usr/share"))
    {
        dirs.push(std::path::PathBuf::from("/usr/share"));
    }
    dirs
}

/// Фон панели LXQt из qss активной темы: правило `LXQtPanel #BackgroundWidget`.
/// Фон панели LXQt: приоритет у qss активной темы (реальный видимый цвет панели),
/// затем panel.conf `background-color`, затем палитра `window_color`.
fn lxqt_background() -> Option<(u8, u8, u8)> {
    if let Some(rgb) = lxqt_theme_background() {
        return Some(rgb);
    }
    let panel = config_path("lxqt/panel.conf");
    if let Some(raw) = ini_value(&panel, "panel1", "background-color") {
        if let Some(rgb) = parse_lxqt_color(&raw) {
            debug!(
                "LXQt panel background from {}: rgb{:?}",
                panel.display(),
                rgb
            );
            return Some(rgb);
        }
    }
    let lxqt = config_path("lxqt/lxqt.conf");
    if let Some(raw) = ini_value(&lxqt, "Palette", "window_color") {
        if let Some(rgb) = parse_lxqt_color(&raw) {
            debug!(
                "LXQt palette window_color from {}: rgb{:?}",
                lxqt.display(),
                rgb
            );
            return Some(rgb);
        }
    }
    None
}

/// Путь к файлу палитры темы LXQt. Палитра (в отличие от каталога темы) лежит
/// в `/usr/share/lxqt/palettes/<Имя>` с заглавной буквы, а имя темы может быть
/// в нижнем регистре — ищем регистронезависимо.
fn lxqt_theme_palette_file() -> Option<std::path::PathBuf> {
    let theme = ini_value(&config_path("lxqt/lxqt.conf"), "General", "theme")?;
    let theme = theme.trim().to_lowercase();
    if theme.is_empty() {
        return None;
    }
    let dirs: Vec<std::path::PathBuf> = xdg_data_dirs()
        .into_iter()
        .map(|d| d.join("lxqt/palettes"))
        .collect();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().to_lowercase() == theme {
                let p = entry.path();
                debug!("LXQt theme palette: {}", p.display());
                return Some(p);
            }
        }
    }
    None
}

/// Значение ключа из секции `[Palette]` в файле палитры.
fn palette_key(file: &std::path::Path, key: &str) -> Option<String> {
    ini_value(file, "Palette", key)
}

/// Сопоставляет QPalette-роль из QSS (`palette(window)`, `palette(window-text)`)
/// с ключом палитры LXQt. Канонические роли Qt.
fn palette_role_to_key(role: &str) -> Option<&'static str> {
    match role.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "text" => Some("text_color"),
        "window" => Some("window_color"),
        "windowtext" => Some("window_text_color"),
        "base" => Some("base_color"),
        "highlight" => Some("highlight_color"),
        "highlightedtext" => Some("highlighted_text_color"),
        "tooltipbase" => Some("tooltip_base_color"),
        "tooltiptext" => Some("tooltip_text_color"),
        "link" => Some("link_color"),
        "linkvisited" => Some("link_visited_color"),
        _ => None,
    }
}

/// Резолвит токен `palette(<роль>)` в цвет из палитры панели (LXQt) или,
/// при её отсутствии, из палитры в `lxqt.conf`.
fn resolve_palette(role: &str) -> Option<(u8, u8, u8)> {
    let key = palette_role_to_key(role)?;
    // Сначала файл палитры темы, затем настроенная палитра lxqt.conf (Palette).
    if let Some(file) = lxqt_theme_palette_file() {
        if let Some(raw) = palette_key(&file, key) {
            if let Some(rgb) = parse_color(&raw) {
                return Some(rgb);
            }
        }
    }
    let lxqt = config_path("lxqt/lxqt.conf");
    if let Some(raw) = ini_value(&lxqt, "Palette", key) {
        if let Some(rgb) = parse_color(&raw) {
            return Some(rgb);
        }
    }
    None
}

/// Цвет из значения QSS, которое может быть явным или токеном `palette(...)`,
/// градиентом (не вычисляем) и т.п.
fn parse_qss_color(raw: &str) -> Option<(u8, u8, u8)> {
    let v = raw.trim();
    // palette(<роль>) — цвет из палитры панели.
    if let Some(inner) = v.strip_prefix("palette(") {
        let role = inner.strip_suffix(')')?;
        return resolve_palette(role);
    }
    parse_color(v)
}

/// Извлекает из qss-текста значение свойства `prop` в указанном наборе
/// селекторов. Возвращает первый разобранный цвет.
///
/// Селектор может быть задан как с открывающей скобкой (`"#BackgroundWidget {"`),
/// так и без неё. Если скобка уже входит в селектор, тело правила берётся сразу
/// после неё — иначе поиск следующей `{` уедет в чужое правило (именно так
/// ломался цвет для темы `system`).
fn qss_color_from_selectors(qss: &str, prop: &str, selectors: &[&str]) -> Option<(u8, u8, u8)> {
    let clean = strip_css_comments(qss);
    for sel in selectors {
        let sel_has_brace = sel.trim_end().ends_with('{');
        let mut rest = clean.as_str();
        while let Some(pos) = rest.find(sel) {
            let after = &rest[pos + sel.len()..];
            let (body, consumed) = if sel_has_brace {
                let Some(end) = after.find('}') else {
                    break;
                };
                (&after[..end], end)
            } else {
                let Some(brace) = after.find('{') else {
                    break;
                };
                let Some(end) = after[brace..].find('}') else {
                    break;
                };
                (&after[brace + 1..brace + end], brace + end)
            };
            for decl in body.split(';') {
                let Some((k, v)) = decl.split_once(':') else {
                    continue;
                };
                if k.trim() == prop {
                    if let Some(rgb) = parse_qss_color(v) {
                        return Some(rgb);
                    }
                }
            }
            rest = &after[consumed..];
        }
    }
    None
}

/// Проверяет, запущен ли процесс с таким именем (по /proc/*/comm).
fn process_running(name: &str) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        if comm.trim() == name {
            return true;
        }
    }
    false
}

fn desktop_contains(needle: &str) -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .map(|v| v.to_ascii_lowercase().contains(needle))
        .unwrap_or(false)
}

/// Фон панели Waybar / swaybar из их конфигов.
fn waybar_background() -> Option<(u8, u8, u8)> {
    if let Ok(css) = std::fs::read_to_string(config_path("waybar/style.css")) {
        if let Some(rgb) = background_from_css(&css) {
            debug!("Waybar background: rgb{:?}", rgb);
            return Some(rgb);
        }
    }
    if let Ok(text) = std::fs::read_to_string(config_path("sway/bar")) {
        let found = text.lines().find_map(|line| {
            let value = line.trim_start().strip_prefix("background")?.trim();
            parse_color(
                value
                    .strip_prefix('#')
                    .map(|v| format!("#{v}"))
                    .as_deref()?,
            )
        });
        if let Some(rgb) = found {
            debug!("swaybar background: rgb{:?}", rgb);
            return Some(rgb);
        }
    }
    None
}

/// Фон панели из конфигов окружения. Приоритет отдаётся той панели, процесс
/// которой реально запущен: переменная XDG_CURRENT_DESKTOP может описывать
/// сессию, а не фактическую панель (например sway + lxqt-panel).
fn panel_background() -> Option<(u8, u8, u8)> {
    let lxqt_running = process_running("lxqt-panel");
    let waybar_running = process_running("waybar");
    let prefer_lxqt = lxqt_running || (!waybar_running && desktop_contains("lxqt"));

    if prefer_lxqt {
        lxqt_background().or_else(waybar_background)
    } else {
        waybar_background().or_else(lxqt_background)
    }
}

fn foreground_for(bg: (u8, u8, u8)) -> Rgba<u8> {
    if luminance(bg.0, bg.1, bg.2) > 0.4 {
        FG_ON_LIGHT
    } else {
        FG_ON_DARK
    }
}

fn to_rgba(rgb: (u8, u8, u8)) -> Rgba<u8> {
    Rgba([rgb.0, rgb.1, rgb.2, 255])
}

/// Цвет текста иконки: тема панели, чёрный/белый по контрасту или заданный.
fn icon_foreground(cfg: &Config) -> Rgba<u8> {
    match cfg.color.mode {
        ColorMode::Theme => theme_foreground(),
        ColorMode::Auto => panel_background().map(foreground_for).unwrap_or(FG_ON_DARK),
        ColorMode::Fixed => to_rgba(cfg.color.fg),
    }
}

/// Цвет шрифта активной темы LXQt (для панели). Приоритет подобран так, чтобы
/// давать правильный индикатор для всех штатных тем LXQt (проверено по всем 13):
///   1. `color` в правиле `Plugin > QToolButton` — цвет текста кнопок плагинов
///      (трей/иконки); наиболее соответствует цвету индикатора;
///   2. `color` в общем правиле `LXQtPanel { … }`;
///   3. `color` в `LXQtPanel #BackgroundWidget { … }`;
///   4. палитра темы `window_text_color` (WindowText).
///
/// Токены `palette(...)` резолвятся из палитры той же темы; индикатор рисуется
/// этим цветом напрямую, а не «по контрасту к фону».
fn lxqt_font_color() -> Option<(u8, u8, u8)> {
    if let Some(qss) = lxqt_theme_panel_qss() {
        if let Ok(text) = std::fs::read_to_string(&qss) {
            if let Some(rgb) = qss_color_from_selectors(&text, "color", &["Plugin > QToolButton"]) {
                debug!("LXQt theme font color (Plugin QToolButton): rgb{:?}", rgb);
                return Some(rgb);
            }
            if let Some(rgb) = qss_color_from_selectors(&text, "color", &["LXQtPanel {"]) {
                debug!("LXQt theme font color (LXQtPanel): rgb{:?}", rgb);
                return Some(rgb);
            }
            if let Some(rgb) = qss_color_from_selectors(&text, "color", &["#BackgroundWidget {"]) {
                debug!("LXQt theme font color (#BackgroundWidget): rgb{:?}", rgb);
                return Some(rgb);
            }
        }
    }
    if let Some(file) = lxqt_theme_palette_file() {
        if let Some(raw) = palette_key(&file, "window_text_color") {
            if let Some(rgb) = parse_color(&raw) {
                debug!("LXQt theme font color (palette window_text): rgb{:?}", rgb);
                return Some(rgb);
            }
        }
    }
    None
}

/// Фон активной темы LXQt (для панели): qss `#BackgroundWidget`, затем палитра
/// темы `window_color`. Токены `palette(...)` резолвятся из палитры темы.
fn lxqt_theme_background() -> Option<(u8, u8, u8)> {
    if let Some(qss) = lxqt_theme_panel_qss() {
        if let Ok(text) = std::fs::read_to_string(&qss) {
            // Резолв palette(text) и т.п., обычные цвета — тоже.
            if let Some(rgb) =
                qss_color_from_selectors(&text, "background", &["#BackgroundWidget {"])
            {
                debug!("LXQt theme background: rgb{:?}", rgb);
                return Some(rgb);
            }
            if let Some(rgb) =
                qss_color_from_selectors(&text, "background-color", &["#BackgroundWidget {"])
            {
                debug!("LXQt theme background-color: rgb{:?}", rgb);
                return Some(rgb);
            }
        }
    }
    if let Some(file) = lxqt_theme_palette_file() {
        if let Some(raw) = palette_key(&file, "window_color") {
            if let Some(rgb) = parse_color(&raw) {
                debug!("LXQt theme background (palette window): rgb{:?}", rgb);
                return Some(rgb);
            }
        }
    }
    None
}

/// Цвет индикатора. Предпочитается цвет шрифта активной темы (панель рисует
/// им свои надписи) — так индикатор всегда согласован с темой. Если шрифт
/// не определён, выбирается чёрный/белый по контрасту с фоном панели.
fn theme_foreground() -> Rgba<u8> {
    if let Some(fg) = lxqt_font_color() {
        return to_rgba(fg);
    }
    if let Some(bg) = panel_background() {
        foreground_for(bg)
    } else {
        FG_ON_DARK
    }
}

/// Каталоги, из которых берётся цвет иконки. Наблюдаем каталоги, а не файлы:
/// редакторы сохраняют тему через временный файл и `rename`, после чего
/// наблюдение за конкретным файлом потерялось бы. Список пуст для `fixed`:
/// цвет не зависит от темы.
fn theme_watch_dirs(mode: ColorMode) -> Vec<std::path::PathBuf> {
    if mode == ColorMode::Fixed {
        return Vec::new();
    }
    let mut dirs = vec![
        config_path("lxqt"),
        config_path("waybar"),
        config_path("sway"),
    ];
    if let Some(dir) = lxqt_theme_panel_qss().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        dirs.push(dir);
    }
    if let Some(dir) = lxqt_theme_palette_file().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        dirs.push(dir);
    }
    dirs.retain(|p| p.is_dir());
    dirs.sort();
    dirs.dedup();
    dirs
}

fn to_argb32_be(img: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::with_capacity((img.width() * img.height() * 4) as usize);
    for p in img.pixels() {
        let [r, g, b, a] = p.0;
        out.push(a);
        out.push(r);
        out.push(g);
        out.push(b);
    }
    out
}

struct KeyboardIndicator {
    current_layout_full: String,
    foreground: Rgba<u8>,
    config: Config,
}

impl Tray for KeyboardIndicator {
    fn id(&self) -> String {
        env!("CARGO_PKG_NAME").into()
    }

    fn title(&self) -> String {
        "Keyboard Layout".into()
    }

    fn icon_name(&self) -> String {
        String::new()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let text = self
            .config
            .layout_text(&self.current_layout_full, layout_short_name);
        let img = generate_icon(&text, self.foreground, &self.config);
        vec![ksni::Icon {
            width: img.width() as i32,
            height: img.height() as i32,
            data: to_argb32_be(&img),
        }]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: self.config.tooltip_text(&self.current_layout_full),
            ..Default::default()
        }
    }
}

struct WaylandState {
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keymap: Option<xkb::Keymap>,
    xkb_state: Option<xkb::State>,
    layout_sender: mpsc::Sender<String>,
    current_layout: String,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        qhandle: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) {
                info!("Keyboard capability detected");
                let keyboard = seat.get_keyboard(qhandle, ());
                state.keyboard = Some(keyboard);
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                info!("Received keymap event (size {})", size);
                if let WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) = format {
                    let context = xkb::Context::new(0);
                    let result = unsafe {
                        xkb::Keymap::new_from_fd(
                            &context,
                            fd,
                            size as usize,
                            xkb::KEYMAP_FORMAT_TEXT_V1,
                            0,
                        )
                    };
                    match result {
                        Ok(Some(keymap)) => {
                            state.xkb_state = Some(xkb::State::new(&keymap));
                            state.keymap = Some(keymap);
                            info!("Keymap successfully initialized");
                        }
                        Ok(None) => warn!("xkbcommon returned None for keymap (parse failed)"),
                        Err(e) => warn!("Failed to read keymap from fd: {}", e),
                    }
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(ref mut xkb_state) = state.xkb_state {
                    xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);

                    let idx = xkb_state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
                    let layout_name = state
                        .keymap
                        .as_ref()
                        .map(|km| km.layout_get_name(idx).to_string())
                        .unwrap_or_else(|| "unknown".to_string());

                    if layout_name != state.current_layout {
                        info!("Layout changed to: {}", layout_name);
                        state.current_layout = layout_name.clone();
                        // try_send работает из синхронного контекста.
                        if let Err(e) = state.layout_sender.try_send(layout_name) {
                            warn!("Failed to queue layout update: {}", e);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Синхронный блокирующий цикл — должен выполняться в отдельном потоке
/// через `tokio::task::spawn_blocking`, иначе он заблокирует рантайм
/// и задача обновления трея не получит управления.
fn wayland_listener(layout_sender: mpsc::Sender<String>) -> Result<()> {
    let conn = Connection::connect_to_env().context("Failed to connect to Wayland display")?;
    let (globals, mut event_queue) = registry_queue_init::<WaylandState>(&conn)
        .context("Failed to initialize registry queue")?;
    let qhandle = event_queue.handle();

    let _seat: wl_seat::WlSeat = globals
        .bind(&qhandle, 1..=7, ())
        .context("Failed to bind wl_seat")?;

    let mut state = WaylandState {
        keyboard: None,
        keymap: None,
        xkb_state: None,
        layout_sender,
        current_layout: String::new(),
    };

    loop {
        event_queue
            .blocking_dispatch(&mut state)
            .context("Failed to dispatch Wayland events")?;
    }
}

/// Единственный экземпляр: `flock` на `$XDG_RUNTIME_DIR/kb-indicator-rs.lock`.
/// Блокировку снимает ядро при завершении процесса, поэтому протухших файлов
/// не бывает, а путь не зависит от того, откуда запущен бинарник.
struct InstanceLock {
    /// Файл держим открытым: закрытие снимает блокировку.
    _file: std::fs::File,
}

fn lock_path() -> std::path::PathBuf {
    match std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|d| !d.trim().is_empty())
    {
        Some(dir) => std::path::Path::new(&dir).join("kb-indicator-rs.lock"),
        // Общий /tmp: имя с uid, иначе пользователи блокировали бы друг друга.
        None => std::env::temp_dir().join(format!("kb-indicator-rs-{}.lock", unsafe {
            libc::geteuid()
        })),
    }
}

/// `Ok(Some)` — блокировка наша, `Ok(None)` — занято другим экземпляром,
/// `Err` — файл недоступен, тогда работаем без защиты от дублей.
fn acquire_lock(path: &std::path::Path) -> std::io::Result<Option<InstanceLock>> {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let err = std::io::Error::last_os_error();
        return match err.kind() {
            std::io::ErrorKind::WouldBlock => Ok(None),
            _ => Err(err),
        };
    }
    let _ = file.set_len(0);
    let _ = writeln!(file, "{}", std::process::id());
    Ok(Some(InstanceLock { _file: file }))
}

/// pid из lock-файла — только для сообщения о дубле.
fn lock_owner(path: &std::path::Path) -> Option<String> {
    let pid = std::fs::read_to_string(path).ok()?;
    let pid = pid.trim().to_string();
    (!pid.is_empty()).then_some(pid)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    if std::env::args_os()
        .skip(1)
        .any(|a| a == "-V" || a == "--version")
    {
        println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    if std::env::args_os()
        .skip(1)
        .any(|a| a == "-h" || a == "--help")
    {
        print!("{}", usage_text());
        return Ok(());
    }

    let lock = lock_path();
    let _instance = match acquire_lock(&lock) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            let pid = lock_owner(&lock)
                .map(|pid| format!(" (pid {pid})"))
                .unwrap_or_default();
            warn!("уже запущен{pid}, второй экземпляр не нужен");
            return Ok(());
        }
        Err(e) => {
            warn!("{}: {e}; работаю без защиты от дублей", lock.display());
            None
        }
    };

    info!("Starting keyboard layout indicator (Wayland event-driven)");

    let (layout_tx, mut layout_rx) = mpsc::channel::<String>(32);

    let cfg = config::load();
    let recheck = cfg.theme_recheck;
    let foreground = icon_foreground(&cfg);
    let theme_cfg = cfg.clone();
    let layout_cfg = cfg.clone();
    let tray = KeyboardIndicator {
        current_layout_full: DEFAULT_LAYOUT.to_string(),
        foreground,
        config: cfg,
    };
    let handle = tray.spawn().await?;

    // Тема меняется по событию: inotify на каталоги темы и SIGHUP для ручного
    // перечитывания. Таймера нет, поэтому иконка и реальный цвет не расходятся.
    let (theme_tx, mut theme_rx) = mpsc::channel::<()>(8);
    let theme_mode = theme_cfg.color.mode;
    theme_watch::spawn(move || theme_watch_dirs(theme_mode), {
        let tx = theme_tx.clone();
        move || {
            let _ = tx.try_send(());
        }
    });
    let theme_handle = handle.clone();
    let theme_task_cfg = theme_cfg.clone();
    tokio::spawn(async move {
        let mut current = icon_foreground(&theme_task_cfg);
        while theme_rx.recv().await.is_some() {
            let next = icon_foreground(&theme_task_cfg);
            if next != current {
                info!("Panel theme changed, updating icon foreground");
                current = next;
                theme_handle
                    .update(move |tray: &mut KeyboardIndicator| {
                        tray.foreground = next;
                    })
                    .await;
            }
        }
    });

    // КРИТИЧНО: блокирующий цикл Wayland выносим в отдельный поток,
    // чтобы он не голодал рантайм `current_thread`.
    let mut wayland_handle = tokio::task::spawn_blocking(move || {
        if let Err(e) = wayland_listener(layout_tx) {
            eprintln!("Wayland listener error: {}", e);
        }
    });

    let tray_handle = handle.clone();
    tokio::spawn(async move {
        while let Some(new_layout) = layout_rx.recv().await {
            info!("Updating tray to layout: {}", new_layout);
            // theme_recheck: перечитать тему перед объявлением состояния.
            let fg = recheck.then(|| icon_foreground(&layout_cfg));
            tray_handle
                .update(move |tray: &mut KeyboardIndicator| {
                    if let Some(fg) = fg {
                        tray.foreground = fg;
                    }
                    tray.current_layout_full = new_layout;
                })
                .await;
        }
    });

    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .context("не удалось подписаться на SIGHUP")?;

    loop {
        tokio::select! {
            _ = &mut wayland_handle => {
                warn!("Wayland listener task finished unexpectedly");
                break;
            }
            _ = tokio::signal::ctrl_c() => {
                info!("Shutdown signal received");
                break;
            }
            _ = sighup.recv() => {
                info!("SIGHUP: перечитываю тему");
                let _ = theme_tx.try_send(());
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod singleton_tests {
    use super::*;

    fn temp_lock(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("kb-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("kb-indicator-rs.lock")
    }

    #[test]
    fn second_instance_is_rejected() {
        let path = temp_lock("lock");
        let first = acquire_lock(&path)
            .expect("открытие lock-файла")
            .expect("первый экземпляр берёт блокировку");
        assert!(
            matches!(acquire_lock(&path), Ok(None)),
            "второй экземпляр не должен её взять"
        );
        let pid = std::process::id().to_string();
        assert_eq!(lock_owner(&path).as_deref(), Some(pid.as_str()));
        drop(first);
        assert!(
            matches!(acquire_lock(&path), Ok(Some(_))),
            "после завершения блокировка свободна"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Любой системный шрифт: тест не зависит ни от DejaVu, ни от fontconfig.
    fn any_font() -> Option<FontArc> {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let id = db.faces().next()?.id;
        db.with_face_data(id, |data, _| FontArc::try_from_vec(data.to_vec()).ok())
            .flatten()
    }

    #[test]
    fn long_text_is_scaled_to_fit() {
        // В сборочном chroot шрифтов нет — это свойство среды, а не ошибка кода:
        // пропускаем с сообщением. Если шрифты есть, тест обязан их проверить.
        let Some(font) = any_font() else {
            eprintln!("пропуск: в системе нет шрифтов");
            return;
        };
        let text = "English (US)";
        let scale = fitted_scale(22, 0.7, text, &font);
        let (w, h) = text_size(scale, &font, text);
        assert!(w <= 22 && h <= 22, "текст {w}x{h} не влез в 22x22");
    }

    #[test]
    fn missing_directory_is_an_error_not_busy() {
        let dir = std::env::temp_dir().join(format!("kb-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            acquire_lock(&dir.join("kb-indicator-rs.lock")).is_err(),
            "нет каталога — это ошибка, а не «занято»"
        );
    }
}

#[cfg(test)]
mod qss_tests {
    use super::*;

    #[test]
    fn comments_do_not_break_utf8() {
        let css = "/* комментарий */\n\
                   #BackgroundWidget { font-family: \"Ы\"; } // хвост\n\
                   #B {}\n";
        let clean = strip_css_comments(css);
        assert!(
            clean.contains("\"Ы\""),
            "не-ASCII вне комментария потерян: {clean:?}"
        );
        assert!(
            !clean.contains("комментарий"),
            "блочный комментарий не удалён"
        );
        assert!(!clean.contains("хвост"), "строчный комментарий не удалён");
        assert!(clean.contains("#B"), "правило после // потеряно: {clean:?}");
    }
}

#[cfg(test)]
mod locale_tests {
    use super::*;

    #[test]
    fn russian_locale_detection() {
        for value in ["ru", "ru_RU.UTF-8", "ru-RU", "ru:en", "RU_ru"] {
            assert!(is_russian_locale(value), "{value} должен быть русским");
        }
        for value in ["", "C", "POSIX", "en_US.UTF-8", "be_BY.UTF-8", "uk_UA"] {
            assert!(!is_russian_locale(value), "{value} не должен быть русским");
        }
    }
}
