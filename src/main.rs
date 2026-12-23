mod config;

use ab_glyph::{FontArc, PxScale};
use anyhow::{Context, Result};
use config::{Config, FontStyle};
use image::{ImageBuffer, Rgba, RgbaImage};
use imageproc::drawing::{draw_text_mut, text_size};
use ksni::{Tray, TrayMethods};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{info, warn};
use tray_common::Theme;
use wayland_client::{
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_keyboard, wl_registry, wl_seat},
    Connection, Dispatch, QueueHandle, WEnum,
};
use xkbcommon::xkb;

const DEFAULT_LAYOUT: &str = "…";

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
    if tray_common::russian() {
        USAGE_RU
    } else {
        USAGE_EN
    }
}

fn layout_short_name(name: &str) -> String {
    if name == DEFAULT_LAYOUT {
        return name.into();
    }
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

/// Цвет текста иконки: тема панели, чёрный/белый по контрасту или заданный.
fn icon_foreground(theme: &Theme) -> Rgba<u8> {
    let color = theme.icon_color();
    Rgba([color.r, color.g, color.b, 255])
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

/// Опубликовать текущую эффективную раскладку, если она изменилась.
/// Вызывается и после `Keymap` (группа 0 нового keymap), и после `Modifiers`.
fn publish_layout(state: &mut WaylandState) {
    let (Some(xkb_state), Some(keymap)) = (&state.xkb_state, &state.keymap) else {
        return;
    };
    let idx = xkb_state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
    let layout_name = keymap.layout_get_name(idx).to_string();
    if layout_name != state.current_layout {
        info!("Layout changed to: {}", layout_name);
        state.current_layout = layout_name.clone();
        // try_send работает из синхронного контекста.
        if let Err(e) = state.layout_sender.try_send(layout_name) {
            warn!("Failed to queue layout update: {}", e);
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
                            publish_layout(state);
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
                if let Some(xkb_state) = state.xkb_state.as_mut() {
                    xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
                publish_layout(state);
            }
            _ => {}
        }
    }
}

/// Пауза перед следующей попыткой подключения.
/// После долгой здоровой работы (>30 с) сбрасывается на 1 с: рестарт после
/// часов uptime не должен ждать минуту. Чистая функция, покрытая тестами.
fn retry_pause(backoff: &mut Duration, ran_for: Duration) -> Duration {
    if ran_for > Duration::from_secs(30) {
        *backoff = Duration::from_secs(1);
    }
    let pause = *backoff;
    *backoff = (*backoff * 2).min(Duration::from_secs(60));
    pause
}

/// Переподключение к композитору: рестарт labwc/sway рвёт соединение, индикатор
/// не должен умирать вместе с ним. Отдельный poll-поток не нужен —
/// `blocking_dispatch` сам возвращает ошибку при обрыве сокета.
fn wayland_listener_with_retry(layout_sender: mpsc::Sender<String>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        // Получатель ушёл — приложение завершается, переподключаться некуда.
        if layout_sender.is_closed() {
            return;
        }
        let started = Instant::now();
        match wayland_listener(layout_sender.clone()) {
            Ok(()) => return,
            Err(e) => {
                let pause = retry_pause(&mut backoff, started.elapsed());
                warn!(
                    "Wayland: {e:#}; переподключение через {} с",
                    pause.as_secs()
                );
                // В spawn_blocking: std::thread::sleep, не tokio::time::sleep.
                std::thread::sleep(pause);
            }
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

    let lock = tray_common::lock_path("kb-indicator-rs");
    let _instance = match tray_common::acquire(&lock) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            let pid = tray_common::owner(&lock)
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
    let theme = Theme::new(
        tray_common::Xdg::from_env(),
        cfg.color.mode.into(),
        cfg.color.fg.into(),
    );
    let foreground = icon_foreground(&theme);
    let layout_theme = theme.clone();
    let tray = KeyboardIndicator {
        current_layout_full: DEFAULT_LAYOUT.to_string(),
        foreground,
        config: cfg,
    };
    let handle = tray.spawn().await?;

    // Тема меняется по событию: inotify на каталоги темы и SIGHUP для ручного
    // перечитывания. Таймера нет, поэтому иконка и реальный цвет не расходятся.
    let (theme_tx, mut theme_rx) = mpsc::channel::<()>(8);
    let watch_theme = theme.clone();
    let _theme_watcher = match tray_common::watch::spawn_with_health(
        move || watch_theme.watch_dirs(),
        {
            let tx = theme_tx.clone();
            move || {
                let _ = tx.try_send(());
            }
        },
        |error| warn!("наблюдение за темой: {error}"),
    ) {
        Ok(watcher) => Some(watcher),
        Err(e) => {
            warn!(
                "наблюдение за темой не запущено: {e}; \
                 SIGHUP перечитывает тему вручную"
            );
            None
        }
    };
    let theme_handle = handle.clone();
    let theme_task_theme = theme.clone();
    tokio::spawn(async move {
        let mut current = icon_foreground(&theme_task_theme);
        while theme_rx.recv().await.is_some() {
            let next = icon_foreground(&theme_task_theme);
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
        wayland_listener_with_retry(layout_tx);
    });

    let tray_handle = handle.clone();
    tokio::spawn(async move {
        while let Some(new_layout) = layout_rx.recv().await {
            info!("Updating tray to layout: {}", new_layout);
            // theme_recheck: перечитать тему перед объявлением состояния.
            let fg = recheck.then(|| icon_foreground(&layout_theme));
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
                warn!("Wayland listener stopped");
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
mod icon_tests {
    use super::*;

    /// Любой системный шрифт: тест не зависит ни от DejaVu, ни от fontconfig.
    fn any_font() -> Option<FontArc> {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let id = db.faces().next()?.id;
        db.with_face_data(id, |data, _| FontArc::try_from_vec(data.to_vec()).ok())
            .flatten()
    }

    #[test]
    fn healthy_run_resets_pause() {
        let mut b = Duration::from_secs(32);
        assert_eq!(
            retry_pause(&mut b, Duration::from_secs(3600)),
            Duration::from_secs(1)
        );
        assert_eq!(b, Duration::from_secs(2));
    }

    #[test]
    fn quick_failures_double_up_to_cap() {
        let mut b = Duration::from_secs(1);
        let pauses: Vec<_> = (0..8)
            .map(|_| retry_pause(&mut b, Duration::from_millis(10)))
            .collect();
        assert_eq!(
            pauses,
            [1, 2, 4, 8, 16, 32, 60, 60].map(Duration::from_secs)
        );
    }

    #[test]
    fn placeholder_is_kept_as_short_name() {
        assert_eq!(layout_short_name(DEFAULT_LAYOUT), DEFAULT_LAYOUT);
        assert_eq!(
            config::Config::default().layout_text(DEFAULT_LAYOUT, layout_short_name),
            DEFAULT_LAYOUT
        );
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
}
