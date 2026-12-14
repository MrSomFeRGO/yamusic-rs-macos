//! Яндекс Музыка RS — неофициальный клиент Яндекс Музыки. Точка входа: один экземпляр
//! на пользователя, выбор рендерера, запуск окна.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod gui;
mod i18n;
mod platform;
mod sprites;
mod vibe;
mod yandex_id;

/// С `panic = "abort"` и без консоли паника закрывает приложение без следа. Пишем в log.txt
/// поток, сообщение и место: стек в сборке со `strip` — одни адреса.
fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        yamusic_core::config::log(format!("паника в потоке «{}»: {}", thread.name().unwrap_or("без имени"), info.to_string().replace('\n', " ")));
        default(info);
    }));
}

fn main() -> Result<(), slint::PlatformError> {
    platform::init_config();
    log_panics();
    platform::init_process();
    // После обновления старая версия ещё закрывается: ждём её до 15 секунд.
    let after_update = std::env::args().any(|a| a == platform::update::AFTER_UPDATE);
    let mut claimed = platform::sys::claim_instance();
    for _ in 0..60 {
        if claimed || !after_update {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        claimed = platform::sys::claim_instance();
    }
    if !claimed {
        // Второй запуск просто показывает уже открытое окно.
        platform::sys::wake_existing();
        return Ok(());
    }
    select_renderer()?;
    // По app_id (Wayland) и WM_CLASS (X11) окружение находит .desktop и значок.
    #[cfg(target_os = "linux")]
    slint::set_xdg_app_id("yamusic-rs")?;
    #[cfg(not(target_os = "macos"))]
    platform::update::cleanup();
    platform::sys::refresh_autostart();
    // Без трея на Linux спрятанное окно было бы не вернуть.
    let start_hidden = cfg!(any(windows, target_os = "macos")) && std::env::args().any(|a| a == "--tray");
    gui::run(start_hidden)
}

/// Программная Skia по умолчанию экономит память.
fn select_renderer() -> Result<(), slint::PlatformError> {
    let backend = |name: &str| slint::BackendSelector::new().backend_name("winit".into()).renderer_name(name.into());
    #[cfg(target_os = "macos")]
    if let Ok(renderer) = std::env::var("YAMUSIC_RENDERER") {
        let selector = backend(&renderer);
        return if renderer == "skia" {
            selector.require_metal().select()
        } else {
            selector.select()
        };
    }
    backend("skia-software").select()
}
