//! macOS: окна и диалоги AppKit, LaunchAgents и один экземпляр через unix-сокет.

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, Bool, Imp, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{sel, AnyThread, MainThreadMarker};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSApplication, NSApplicationTerminateReply, NSImage, NSMenu, NSModalResponseOK, NSOpenPanel, NSScreen, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowDidEnterFullScreenNotification, NSWindowDidExitFullScreenNotification,
    NSWindowStyleMask, NSWindowTitleVisibility,
    NSWindowWillEnterFullScreenNotification,
};
use objc2_foundation::{
    ns_string, NSArray, NSActivityOptions, NSBundle, NSData, NSDictionary, NSHomeDirectory, NSLocale, NSProcessInfo,
    NSNotificationCenter, NSString, NSURL, NSUserDefaults,
};
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;
use std::cell::{Cell, RefCell};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;
use yamusic_core::api::types::Res;

pub(super) const APP_ID: &str = "io.github.spolzermod.yamusic-rs";

fn home() -> PathBuf {
    autoreleasepool(|_| PathBuf::from(NSHomeDirectory().to_string()))
}

pub fn config_base() -> PathBuf {
    home().join("Library/Application Support")
}

pub fn cache_base() -> PathBuf {
    home().join("Library/Caches")
}

pub fn music_dir() -> PathBuf {
    home().join("Music")
}

pub fn hostname() -> Option<String> {
    let name = autoreleasepool(|_| NSProcessInfo::processInfo().hostName().to_string());
    (!name.is_empty()).then_some(name)
}

pub fn preferred_languages() -> Vec<String> {
    autoreleasepool(|_| NSLocale::preferredLanguages().iter().map(|lang| lang.to_string()).collect())
}

pub fn system_light_theme() -> bool {
    autoreleasepool(|_| {
        let Some(mtm) = MainThreadMarker::new() else { return true };
        let app = NSApplication::sharedApplication(mtm);
        let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        let names = NSArray::from_slice(&[light, dark]);
        app.effectiveAppearance().bestMatchFromAppearancesWithNames(&names).as_deref() != Some(dark)
    })
}

struct ApplicationActions {
    reopen: fn(),
    quit: fn(),
    open_url: fn(String),
}

static APP_ACTIONS: OnceLock<ApplicationActions> = OnceLock::new();

thread_local! {
    static TERMINATION_PENDING: Cell<bool> = const { Cell::new(false) };
    static FULLSCREEN_OBSERVERS: RefCell<Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>> = const { RefCell::new(Vec::new()) };
    static FULLSCREEN_GENERATION: Cell<u64> = const { Cell::new(0) };
    static ACTIVE_SPACE_BEHAVIOR: RefCell<Option<(Retained<NSWindow>, NSWindowCollectionBehavior)>> = const { RefCell::new(None) };
    static MINI_RESTORE_MOVE: Cell<bool> = const { Cell::new(false) };
    static ACTIVE_SPACE_GENERATION: Cell<u64> = const { Cell::new(0) };
    static DEFERRED_SPACE_RESTORE: Cell<Option<u64>> = const { Cell::new(None) };
}

pub fn reply_to_termination() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    if TERMINATION_PENDING.replace(false) {
        NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(true);
    }
}

pub fn bind_application(reopen: fn(), quit: fn(), open_url: fn(String)) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    let Some(delegate) = app.delegate() else { return };
    let _ = APP_ACTIONS.set(ApplicationActions { reopen, quit, open_url });

    extern "C" fn should_reopen(_: &AnyObject, _: Sel, _: &NSApplication, _visible: Bool) -> Bool {
        let _ = slint::invoke_from_event_loop(|| {
            if let Some(mtm) = MainThreadMarker::new() {
                if NSApplication::sharedApplication(mtm).isActive() {
                    if let Some(actions) = APP_ACTIONS.get() {
                        (actions.reopen)();
                    }
                }
            }
        });
        Bool::YES
    }

    extern "C" fn should_terminate(_: &AnyObject, _: Sel, _: &NSApplication) -> NSApplicationTerminateReply {
        if APP_ACTIONS.get().is_some_and(|actions| slint::invoke_from_event_loop(actions.quit).is_ok()) {
            TERMINATION_PENDING.set(true);
            return NSApplicationTerminateReply::TerminateLater;
        }
        NSApplicationTerminateReply::TerminateNow
    }

    extern "C" fn open_urls(_: &AnyObject, _: Sel, _: &NSApplication, urls: &NSArray<NSURL>) {
        let Some(actions) = APP_ACTIONS.get() else { return };
        for url in urls.iter() {
            if let Some(value) = url.absoluteString() {
                let link = value.to_string();
                let _ = slint::invoke_from_event_loop(move || (actions.open_url)(link));
            }
        }
    }

    extern "C" fn dock_menu(_: &AnyObject, _: Sel, _: &NSApplication) -> *mut NSMenu {
        MainThreadMarker::new()
            .and_then(super::menubar::dock_menu)
            .map_or(std::ptr::null_mut(), Retained::autorelease_return)
    }

    // В winit 0.30 этих методов нет. Дополняем его делегат, сохраняя все его обработчики.
    let object: &AnyObject = delegate.as_ref();
    let class = std::ptr::from_ref(object.class()).cast_mut();
    let reopen_types = if cfg!(target_arch = "aarch64") { c"B@:@B" } else { c"c@:@c" };
    unsafe {
        objc2::ffi::class_addMethod(class, sel!(applicationShouldHandleReopen:hasVisibleWindows:),
            std::mem::transmute::<extern "C" fn(&AnyObject, Sel, &NSApplication, Bool) -> Bool, Imp>(should_reopen),
            reopen_types.as_ptr());
        objc2::ffi::class_addMethod(class, sel!(applicationShouldTerminate:),
            std::mem::transmute::<extern "C" fn(&AnyObject, Sel, &NSApplication) -> NSApplicationTerminateReply, Imp>(should_terminate),
            c"Q@:@".as_ptr());
        objc2::ffi::class_addMethod(class, sel!(application:openURLs:),
            std::mem::transmute::<extern "C" fn(&AnyObject, Sel, &NSApplication, &NSArray<NSURL>), Imp>(open_urls),
            c"v@:@@".as_ptr());
        objc2::ffi::class_addMethod(class, sel!(applicationDockMenu:),
            std::mem::transmute::<extern "C" fn(&AnyObject, Sel, &NSApplication) -> *mut NSMenu, Imp>(dock_menu),
            c"@@:@".as_ptr());
        // AppKit запоминает, какие методы есть у делегата, при его установке.
        app.setDelegate(None);
        app.setDelegate(Some(&delegate));
    }
}

fn window(w: &slint::Window) -> Option<Retained<NSWindow>> {
    MainThreadMarker::new()?;
    w.with_winit_window(|w| {
        let handle = w.window_handle().ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
        // AppKit отдаёт NSView окна. Пока открыт handle, представление живо.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        view.window()
    }).flatten()
}

pub fn is_key_window(w: &slint::Window) -> bool {
    window(w).is_some_and(|w| w.isKeyWindow())
}

pub fn created(w: &slint::Window) -> bool {
    window(w).is_some()
}

pub fn mini_all_spaces() -> bool {
    NSUserDefaults::standardUserDefaults().boolForKey(ns_string!("MiniAllSpaces"))
}

pub fn toggle_mini_all_spaces() {
    NSUserDefaults::standardUserDefaults().setBool_forKey(!mini_all_spaces(), ns_string!("MiniAllSpaces"));
}

pub fn set_mini_all_spaces(w: &slint::Window, enabled: bool) {
    let Some(w) = window(w) else { return };
    if w.styleMask().contains(NSWindowStyleMask::FullScreen) { return; }
    let behavior = w.collectionBehavior();
    let join = NSWindowCollectionBehavior::CanJoinAllSpaces;
    if behavior.contains(join) == enabled { return; }
    // Отложенное восстановление после reveal не должно отменить смену режима.
    let saved = ACTIVE_SPACE_BEHAVIOR.with_borrow_mut(|saved| {
        saved.take_if(|(owner, _)| std::ptr::eq(&**owner, &*w))
    });
    let original = saved.map_or(behavior, |(_, original)| original);
    let active = NSWindowCollectionBehavior::MoveToActiveSpace;
    let wanted = if enabled {
        MINI_RESTORE_MOVE.set(original.contains(active));
        (original - active) | join
    } else if MINI_RESTORE_MOVE.take() {
        (original - join) | active
    } else {
        original - join
    };
    w.setCollectionBehavior(wanted);
}

pub fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

/// Окно должно появляться на текущем рабочем столе (Space), а не на том, где его закрыли.
/// AppKit переносит окно в момент вывода вперёд, поэтому поведение временно выставляется заранее,
/// а затем исходное значение возвращается (паттерн Chromium).
fn move_to_active_space(w: &NSWindow) -> bool {
    // В нативном полноэкранном режиме у окна собственный Space, и поведение менять нельзя.
    if w.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return false;
    }
    let behavior = w.collectionBehavior();
    if behavior.contains(NSWindowCollectionBehavior::CanJoinAllSpaces) {
        return false;
    }
    ACTIVE_SPACE_BEHAVIOR.with(|saved| {
        let mut saved = saved.borrow_mut();
        // Несколько показов подряд не должны затереть исходное поведение временным.
        if saved.as_ref().is_none_or(|(window, _)| !std::ptr::eq(&**window, w)) {
            *saved = Some((Retained::from(w), behavior));
        }
    });
    // `CanJoinAllSpaces` и `MoveToActiveSpace` взаимоисключающие, AppKit проверяет это.
    let wanted = (behavior - NSWindowCollectionBehavior::CanJoinAllSpaces)
        | NSWindowCollectionBehavior::MoveToActiveSpace;
    if wanted != behavior {
        w.setCollectionBehavior(wanted);
    }
    true
}

fn restore_active_space(window: &NSWindow, generation: u64) {
    if ACTIVE_SPACE_GENERATION.get() != generation {
        return;
    }
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        DEFERRED_SPACE_RESTORE.set(Some(generation));
        return;
    }
    let saved = ACTIVE_SPACE_BEHAVIOR.with(|saved| {
        saved.borrow_mut().take_if(|(owner, _)| std::ptr::eq(&**owner, window))
    });
    if let Some((_, behavior)) = saved {
        window.setCollectionBehavior(behavior);
    }
}

fn restore_active_space_later(w: &Retained<NSWindow>) {
    let window = w.clone();
    let generation = ACTIVE_SPACE_GENERATION.get().wrapping_add(1);
    ACTIVE_SPACE_GENERATION.set(generation);
    DEFERRED_SPACE_RESTORE.set(None);
    slint::Timer::single_shot(Duration::from_millis(120), move || {
        restore_active_space(&window, generation);
    });
}

/// Подготовить окно к показу из трея: оно должно открыться на текущем рабочем столе.
pub fn prepare_reveal(w: &slint::Window) {
    if let Some(w) = window(w) {
        if move_to_active_space(&w) {
            restore_active_space_later(&w);
        }
    }
}

pub fn prepare(w: &slint::Window) {
    set_dark_titlebar(w, !system_light_theme());
    let Some(mtm) = MainThreadMarker::new() else { return };
    if !NSBundle::mainBundle().bundlePath().to_string().ends_with(".app") {
        let data = NSData::with_bytes(include_bytes!("../../../packaging/icons/256.png"));
        if let Some(icon) = NSImage::initWithData(NSImage::alloc(), &data) {
            unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&icon)) };
        }
    }
}

pub fn set_dark_titlebar(w: &slint::Window, dark: bool) {
    let Some(w) = window(w) else { return };
    let mask = w.styleMask();
    // winit пересоздаёт маску при переключении рамки.
    if mask.contains(NSWindowStyleMask::Titled) && !mask.contains(NSWindowStyleMask::FullSizeContentView) {
        w.setStyleMask(mask | NSWindowStyleMask::FullSizeContentView);
        w.setTitlebarAppearsTransparent(true);
        w.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        if let Some(view) = w.contentView() {
            let _ = w.makeFirstResponder(Some(&view));
        }
    }
    let name = unsafe { if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
    w.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
}

pub fn raise(w: &slint::Window) {
    let (Some(mtm), Some(w)) = (MainThreadMarker::new(), window(w)) else { return };
    let temporary_space = move_to_active_space(&w);
    if w.isMiniaturized() {
        w.deminiaturize(None);
    }
    let app = NSApplication::sharedApplication(mtm);
    if objc2::available!(macos = 14) {
        app.activate();
    } else {
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
    w.makeKeyAndOrderFront(None);
    // Поверх окон других приложений, даже если система не отдала активацию.
    w.orderFrontRegardless();
    if temporary_space {
        restore_active_space_later(&w);
    }
}

pub fn minimize(w: &slint::Window) {
    if let Some(w) = window(w) {
        w.miniaturize(None);
    }
}

pub fn is_shown(w: &slint::Window) -> bool {
    window(w).is_some_and(|w| w.isVisible())
}

pub fn is_minimized(w: &slint::Window) -> bool {
    window(w).is_some_and(|w| w.isMiniaturized())
}

pub fn watch_native_fullscreen(w: &slint::Window, changed: fn(bool)) -> bool {
    let Some(w) = window(w) else { return false };
    let center = NSNotificationCenter::defaultCenter();
    FULLSCREEN_GENERATION.set(FULLSCREEN_GENERATION.get().wrapping_add(1));
    FULLSCREEN_OBSERVERS.with(|observers| {
        let mut observers = observers.borrow_mut();
        for observer in observers.drain(..) {
            unsafe { center.removeObserver(observer.as_ref()) };
        }
        enum Transition { Entering, Entered, Exited }
        for (name, transition) in unsafe {
            [
                (NSWindowWillEnterFullScreenNotification, Transition::Entering),
                (NSWindowDidEnterFullScreenNotification, Transition::Entered),
                (NSWindowDidExitFullScreenNotification, Transition::Exited),
            ]
        } {
            let window = w.clone();
            let block = block2::RcBlock::new(move |_| {
                let generation = FULLSCREEN_GENERATION.get().wrapping_add(1);
                FULLSCREEN_GENERATION.set(generation);
                if matches!(transition, Transition::Entering) {
                    // Об ошибке входа AppKit сообщает только делегату winit. Если DidEnter
                    // не пришёл, сверяемся с окном после анимации, не подменяя делегат.
                    let window = window.clone();
                    slint::Timer::single_shot(Duration::from_secs(2), move || {
                        if FULLSCREEN_GENERATION.get() == generation
                            && !window.styleMask().contains(NSWindowStyleMask::FullScreen)
                        {
                            if let Some(space) = DEFERRED_SPACE_RESTORE.take() {
                                restore_active_space(&window, space);
                            }
                            changed(false);
                        }
                    });
                } else if matches!(transition, Transition::Exited) {
                    if let Some(space) = DEFERRED_SPACE_RESTORE.take() {
                        restore_active_space(&window, space);
                    }
                }
                changed(!matches!(transition, Transition::Exited));
            });
            // Уведомления относятся только к этому NSWindow.
            observers.push(unsafe { center.addObserverForName_object_queue_usingBlock(
                Some(name), Some(w.as_ref()), None, &block,
            ) });
        }
    });
    w.styleMask().contains(NSWindowStyleMask::FullScreen)
}

pub fn is_maximized(w: &slint::Window) -> bool {
    w.with_winit_window(|w| w.is_maximized()).unwrap_or(false)
}

pub fn scale(w: &slint::Window) -> f32 {
    w.with_winit_window(|w| w.scale_factor() as f32).unwrap_or(1.0)
}

pub fn work_area(w: &slint::Window) -> (i32, i32, i32, i32) {
    let area = || {
        let mtm = MainThreadMarker::new()?;
        let primary = NSScreen::screens(mtm).firstObject()?;
        let screen = window(w).and_then(|w| w.screen()).unwrap_or_else(|| primary.clone());
        let frame = screen.visibleFrame();
        let k = f64::from(scale(w));
        let px = |pt: f64| (pt * k).round() as i32;
        // Как в winit: начало координат в левом верхнем углу основного экрана.
        let bottom = primary.frame().size.height - frame.origin.y;
        Some((px(frame.origin.x), px(bottom - frame.size.height), px(frame.origin.x + frame.size.width), px(bottom)))
    };
    area().unwrap_or_else(|| {
        let s = w.size();
        (0, 0, s.width as i32, s.height as i32)
    })
}

pub fn wheel_px(_horizontal: bool) -> Option<f32> {
    None
}

fn pick(title: &str, extensions: &[&str], multiple: bool, folder: Option<&str>) -> Vec<String> {
    let Some(mtm) = MainThreadMarker::new() else { return Vec::new() };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setTitle(Some(&NSString::from_str(title)));
    panel.setAllowsMultipleSelection(multiple);
    panel.setCanChooseDirectories(folder.is_some());
    panel.setCanChooseFiles(folder.is_none());
    if let Some(start) = folder.filter(|start| !start.is_empty()) {
        panel.setDirectoryURL(Some(&NSURL::fileURLWithPath_isDirectory(&NSString::from_str(start), true)));
    }
    if !extensions.is_empty() {
        let types: Retained<NSArray<_>> = extensions.iter().map(|ext| NSString::from_str(ext)).collect();
        // Фильтр по расширениям доступен и до появления UTType в macOS 11.
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&types));
    }
    if panel.runModal() != NSModalResponseOK {
        return Vec::new();
    }
    panel.URLs().iter().filter_map(|url| url.path().map(|path| path.to_string())).collect()
}

pub fn pick_image(_: &slint::Window, title: &str) -> Option<String> {
    pick(title, &["jpg", "jpeg", "png"], false, None).into_iter().next()
}

pub fn pick_audio(_: &slint::Window, title: &str) -> Vec<String> {
    pick(title, &["mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma"], true, None)
}

pub fn pick_folder(_: &slint::Window, title: &str, start: &str) -> Option<String> {
    pick(title, &[], false, Some(start)).into_iter().next()
}

fn open(args: &[&str]) {
    if let Ok(mut child) = Command::new("open").args(args).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

pub fn open_url(url: &str) {
    open(&[url]);
}

pub fn reveal_file(path: &str) {
    open(&["-R", path]);
}

pub fn copy_text(text: &str) {
    if let Ok(mut clipboard) = arboard::Clipboard::new() {
        let _ = clipboard.set_text(text);
    }
}

pub fn copy_image(width: u32, height: u32, rgba: &[u8]) {
    if let Ok(mut clipboard) = arboard::Clipboard::new() {
        let _ = clipboard.set_image(arboard::ImageData { width: width as usize, height: height as usize, bytes: rgba.into() });
    }
}

pub fn release_memory() {}

fn autostart_file() -> PathBuf {
    home().join("Library/LaunchAgents").join(format!("{APP_ID}.plist"))
}

pub fn autostart_enabled() -> bool {
    autostart_file().is_file()
}

fn is_app_bundle(exe: &std::path::Path) -> bool {
    let Some(bundle) = exe.parent().and_then(|dir| dir.parent()).and_then(|dir| dir.parent()) else {
        return false;
    };
    bundle.extension().is_some_and(|ext| ext == "app")
        && exe.starts_with(bundle.join("Contents/MacOS"))
        && !["/Volumes", "/private/var/folders", "/var/folders", "/private/tmp", "/tmp"]
            .iter().any(|root| exe.starts_with(root))
        && !exe.components().any(|component| {
            let name = component.as_os_str();
            name == "target" || name == "AppTranslocation"
        })
}

fn autostart_exe() -> Res<PathBuf> {
    let exe = std::env::current_exe().map_err(|_| "не найден путь к приложению")?;
    if is_app_bundle(&exe) {
        Ok(exe)
    } else {
        Err("автозапуск доступен только для установленного .app".into())
    }
}

fn write_autostart(file: &std::path::Path, exe: &std::path::Path) -> Res<()> {
    let exe = exe.to_str().ok_or("некорректный путь к приложению")?;
    let exe = exe.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let entry = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{APP_ID}</string>
<key>ProgramArguments</key><array><string>{exe}</string><string>--tray</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>
"#
    );
    fs::create_dir_all(file.parent().unwrap()).map_err(|_| "не удалось создать папку LaunchAgents")?;
    let path = file.to_str().ok_or("некорректный путь к LaunchAgents")?;
    autoreleasepool(|_| {
        NSData::with_bytes(entry.as_bytes()).writeToFile_atomically(&NSString::from_str(path), true)
            .then_some(()).ok_or_else(|| "не удалось сохранить автозапуск".into())
    })
}

pub fn set_autostart(on: bool) -> bool {
    let exe = match autostart_exe() {
        Ok(exe) => exe,
        Err(e) => {
            yamusic_core::config::log(e);
            return false;
        }
    };
    let file = autostart_file();
    if on {
        write_autostart(&file, &exe).map_err(yamusic_core::config::log).is_ok()
    } else {
        match fs::remove_file(file) {
            Ok(()) => true,
            Err(e) => e.kind() == ErrorKind::NotFound,
        }
    }
}

pub fn refresh_autostart() {
    let file = autostart_file();
    if !file.is_file() {
        return;
    }
    let Ok(exe) = autostart_exe() else { return };
    // Другую установленную копию можно выбрать явно в настройках. Автоматически
    // поправляем путь лишь после перемещения или удаления прежней копии.
    let previous = autoreleasepool(|_| {
        let path = NSString::from_str(file.to_str()?);
        // Ключи plist — строки, типы значений проверяем перед использованием.
        #[allow(deprecated)]
        let info = unsafe { NSDictionary::<NSString, AnyObject>::dictionaryWithContentsOfFile(&path) }?;
        let args = info.objectForKey(ns_string!("ProgramArguments"))?;
        let first = args.downcast_ref::<NSArray>()?.firstObject()?;
        Some(PathBuf::from(first.downcast_ref::<NSString>()?.to_string()))
    });
    if previous.is_some_and(|path| is_app_bundle(&path) && path.is_file()) {
        return;
    }
    let _ = write_autostart(&file, &exe).map_err(yamusic_core::config::log);
}

#[cfg(test)]
#[test]
fn autostart_ignores_temporary_bundles() {
    for root in ["/Volumes/Музыка", "/private/var/folders/ab", "/var/folders/a/T", "/tmp",
        "/private/tmp", "/Users/test/AppTranslocation/id/d", "/dev/target/macos"]
    {
        let exe = PathBuf::from(root).join("Музыка.app/Contents/MacOS/yamusic-rs");
        assert!(!is_app_bundle(&exe), "{root}");
    }
    for root in ["/Applications", "/Users/test/Applications", "/Users/test/Volumes"] {
        let exe = PathBuf::from(root).join("Музыка.app/Contents/MacOS/yamusic-rs");
        assert!(is_app_bundle(&exe), "{root}");
    }
    assert!(!is_app_bundle(std::path::Path::new("/dev/fast/yamusic-rs")));
}

static LISTENER: OnceLock<(PathBuf, UnixListener)> = OnceLock::new();

fn socket_path() -> PathBuf {
    cache_base().join("yamusic-rs/instance.sock")
}

pub fn claim_instance() -> bool {
    let path = socket_path();
    if let Err(e) = fs::create_dir_all(path.parent().unwrap()) {
        yamusic_core::config::log(format!("не удалось создать папку сокета: {e}"));
        return true;
    }
    // Блокировка нужна только на время захвата, чтобы два запуска не удалили один старый сокет.
    let Ok(lock) = OpenOptions::new().write(true).create(true).truncate(false).open(path.with_extension("lock")) else { return true };
    if lock.lock().is_err() {
        return true;
    }
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            match UnixStream::connect(&path) {
                Ok(_) => return false,
                Err(e) if matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => {}
                Err(e) => {
                    yamusic_core::config::log(format!("не удалось подключиться к сокету приложения: {e}"));
                    return false;
                }
            }
            if path.symlink_metadata().is_ok_and(|m| m.file_type().is_socket()) {
                let _ = fs::remove_file(&path);
            }
            let Ok(listener) = UnixListener::bind(&path) else { return true };
            listener
        }
        Err(_) => return true,
    };
    let _ = LISTENER.set((path, listener));
    true
}

pub fn wake_existing() {
    if let Ok(mut stream) = UnixStream::connect(socket_path()) {
        let _ = stream.write_all(b"show");
    }
}

pub fn on_wake(f: impl Fn() + Send + 'static) {
    let Some(listener) = LISTENER.get().map(|(_, listener)| listener) else { return };
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0; 4];
            if stream.read(&mut buf).is_ok_and(|n| n > 0) {
                f();
            }
        }
    });
}

pub fn cleanup() {
    if let Some((path, _)) = LISTENER.get() {
        let _ = fs::remove_file(path);
    }
}

thread_local! {
    static ACTIVITY: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>> = const { RefCell::new(None) };
}

/// На главном потоке удерживает активность воспроизведения, разрешая системе засыпать.
pub fn set_app_nap_disabled(disabled: bool) {
    ACTIVITY.with(|activity| {
        let mut activity = activity.borrow_mut();
        let info = NSProcessInfo::processInfo();
        if disabled {
            activity.get_or_insert_with(|| info.beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                &NSString::from_str("Воспроизведение музыки"),
            ));
        } else if let Some(token) = activity.take() {
            unsafe { info.endActivity(&token) };
        }
    });
}
