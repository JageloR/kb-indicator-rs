//! Хук на смену оформления: inotify на каталоги, из которых берётся цвет
//! иконки. Таймера нет: изменился файл темы — пришло событие, программа
//! перечитывает цвет и обновляет иконку, только если он действительно другой.
//!
//! Наблюдение идёт в отдельном потоке: `inotify` блокирующий, а рантайм
//! `current_thread` не должен ждать файловых событий. Поток завершается
//! вместе с процессом; канал закрывается — поток выходит по ошибке записи.

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::Duration;

/// События, которыми заканчивается сохранение файла: часть редакторов
/// пишет через временный файл и `rename`, часть — через `truncate`+запись.
const MASK: u32 = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE;

/// Запустить наблюдение за каталогами. `dirs` вызывается при старте и после
/// каждого события: смена темы может добавить каталог, который иначе остался
/// бы без наблюдения. Пустой список — наблюдать нечего.
pub fn spawn(dirs: impl Fn() -> Vec<PathBuf> + Send + 'static, notify: impl Fn() + Send + 'static) {
    if dirs().is_empty() {
        return;
    }
    if let Err(e) = std::thread::Builder::new()
        .name("theme-watch".into())
        .spawn(move || run(dirs, notify))
    {
        eprintln!("kb-indicator-rs: наблюдение за темой не запущено: {e}");
    }
}

fn run(dirs: impl Fn() -> Vec<PathBuf>, notify: impl Fn()) {
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if fd < 0 {
        eprintln!(
            "kb-indicator-rs: inotify_init1: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };

    let initial = dirs();
    let watched = add_watches(&fd, &initial);
    if watched == 0 {
        eprintln!("kb-indicator-rs: наблюдение за темой: ни один каталог не удалось открыть");
        return;
    }
    if watched < initial.len() {
        eprintln!(
            "kb-indicator-rs: наблюдение за темой: открыто {watched} из {} каталогов",
            initial.len()
        );
    }

    let mut buf = [0u8; 8192];
    loop {
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            // Сигнал (например, SIGHUP) прерывает read; это не повод бросать
            // наблюдение и оставаться без событий темы до перезапуска.
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if n == 0 {
            break;
        }
        notify();
        // Смена темы могла добавить каталог: пересобираем наблюдения.
        let _ = add_watches(&fd, &dirs());
        // Одно сохранение даёт пачку событий; даём им собраться, чтобы
        // не перечитывать тему несколько раз подряд.
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Добавляет наблюдения за каталогами; уже открытые повторно не дублируются.
fn add_watches(fd: &OwnedFd, dirs: &[PathBuf]) -> usize {
    let mut watched = 0;
    for dir in dirs {
        let Ok(path) = CString::new(dir.as_os_str().as_encoded_bytes()) else {
            continue;
        };
        if unsafe { libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), MASK) } >= 0 {
            watched += 1;
        }
    }
    watched
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn file_change_sends_event() {
        let dir = std::env::temp_dir().join(format!("kb-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        let watch_dir = dir.clone();
        spawn(
            move || vec![watch_dir.clone()],
            move || {
                let _ = tx.send(());
            },
        );
        // Наблюдение ставится в потоке: пишем, пока событие не придёт.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            std::fs::write(dir.join("lxqt.conf"), "theme = x\n").unwrap();
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(()) => break,
                Err(_) if std::time::Instant::now() < deadline => continue,
                Err(e) => panic!("inotify не сообщил об изменении файла: {e}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
