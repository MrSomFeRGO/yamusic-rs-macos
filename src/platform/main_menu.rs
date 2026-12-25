//! Главное меню AppKit и общий со строкой меню список устройств Ynison.

use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSEventModifierFlags as Flags, NSMenu, NSMenuDelegate, NSMenuItem};
use objc2_foundation::{ns_string, NSObject, NSObjectProtocol, NSString};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use yamusic_core::api::{
    ynison::{self, Device},
    Res,
};
use yamusic_core::player::{Cmd, Player, Repeat, Shared};

use super::{menubar, nowplaying, sys, MediaEvent};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Action {
    Settings,
    Clipboard,
    Close,
    Minimize,
    Search,
    Play,
    Next,
    Prev,
    Like,
    Repeat(Repeat),
    Shuffle,
    Sleep(u64),
    EndOfTrack,
    Show,
    Back,
    Forward,
    Queue,
    Mini,
    OnTop,
    AllSpaces,
    Edit(char, bool),
}

#[derive(Default)]
pub(crate) struct WindowState {
    pub mini: bool,
    pub top: bool,
    pub back: bool,
    pub forward: bool,
    pub fullscreen: bool,
    pub editing: bool,
    pub key_window: bool,
    pub crossfade: Duration,
}

struct Menu {
    target: Retained<MainMenuTarget>,
    actions: Vec<Action>,
    play_event: Cell<MediaEvent>,
    player: Player,
    dispatch: fn(Action),
    drain_transport: fn(),
    play_request: fn() -> u64,
    state: fn() -> WindowState,
    token: fn() -> Option<String>,
    session: fn() -> u64,
    devices: Retained<NSMenu>,
    list: RefCell<Devices>,
    redraw: Cell<bool>,
    sleep: RefCell<Option<Sleep>>,
}

thread_local! {
    static MENU: RefCell<Option<Rc<Menu>>> = const { RefCell::new(None) };
}

fn current() -> Option<Rc<Menu>> {
    MENU.with_borrow(Clone::clone)
}

enum Sleep {
    Deadline(u64, Instant),
    Track { id: String, request: u64, crossfade: Duration, near_end: bool },
}

#[derive(PartialEq, Debug)]
enum SleepAction {
    Wait,
    Cancel,
    Pause,
}

impl Sleep {
    fn near_end(state: &Shared, crossfade: Duration) -> bool {
        // При кроссфейде движок меняет трек уже в начале затухания.
        let fade = crossfade.as_secs_f32();
        let fade = if state.repeat != Repeat::One && state.duration > 3.0 * fade { fade } else { 0.0 };
        state.playing && !state.paused && !state.loading && state.duration > 1.0
            && state.duration - state.position < fade + 0.8
    }

    fn poll(&mut self, state: &Shared, current_request: u64) -> SleepAction {
        use SleepAction::*;
        match self {
            Self::Deadline(_, deadline) => if Instant::now() >= *deadline { Pause } else { Wait },
            Self::Track { id, request, crossfade, near_end } => {
                // Ручные Next, Prev и пауза меняют play_request до ответа движка.
                if current_request != *request || state.paused {
                    return Cancel;
                }
                if state.track.as_ref().is_none_or(|t| t.id != *id) {
                    return if *near_end { Pause } else { Cancel };
                }
                // Перемотка назад и буферизация того же трека не означают его конец.
                *near_end = Self::near_end(state, *crossfade);
                // При повторе одного трека ID не сменится. Останавливаем на последнем
                // интервале таймера, пока ещё видим конец, а не по скачку позиции к нулю.
                if state.repeat == Repeat::One && *near_end && state.duration - state.position <= 0.25 {
                    return Pause;
                }
                Wait
            }
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct MainMenuTarget;

    unsafe impl NSObjectProtocol for MainMenuTarget {}

    unsafe impl NSMenuDelegate for MainMenuTarget {
        #[unsafe(method(menuNeedsUpdate:))]
        fn update(&self, menu: &NSMenu) {
            let Some(main) = current() else { return };
            if std::ptr::eq(menu, &*main.devices) { return; }
            let state = (main.state)();
            let player = main.player.state();
            let wave = player.source.station().is_some();
            let sleep = main.sleep.borrow();
            for item in menu.itemArray().iter() {
                if item.action() == Some(sel!(toggleFullScreen:)) {
                    item.setEnabled(!state.mini && state.key_window);
                    item.setTitle(if state.fullscreen { ns_string!("Выйти из полноэкранного режима") }
                        else { ns_string!("Перейти в полноэкранный режим") });
                    continue;
                }
                let Some(&action) = main.actions.get(item.tag().wrapping_sub(1) as usize) else { continue };
                let checked = match action {
                    Action::Play => {
                        // Выполняем именно показанную команду, даже если за время открытия
                        // меню состояние успело измениться с другого устройства.
                        let pause = !player.paused && (player.track.is_some() || player.loading);
                        main.play_event.set(if pause { MediaEvent::Pause } else { MediaEvent::Play });
                        item.setTitle(if pause { ns_string!("Пауза") } else { ns_string!("Играть") });
                        false
                    }
                    Action::Like => {
                        item.setEnabled(player.track.is_some());
                        player.track.as_ref().is_some_and(|t| main.player.is_liked(&t.id))
                    }
                    Action::Shuffle => {
                        item.setEnabled(!wave);
                        !wave && player.shuffle
                    }
                    Action::Repeat(mode) => {
                        item.setEnabled(!wave || mode != Repeat::All);
                        player.repeat == mode
                    }
                    Action::Mini => { item.setEnabled(!state.fullscreen); state.mini }
                    Action::OnTop => state.top,
                    Action::AllSpaces => sys::mini_all_spaces(),
                    Action::Back => { item.setEnabled(state.back); false }
                    Action::Forward => { item.setEnabled(state.forward); false }
                    Action::Queue => { item.setEnabled(player.track.is_some()); false }
                    Action::Sleep(0) => { item.setEnabled(sleep.is_some()); false }
                    Action::Sleep(n) => matches!(&*sleep, Some(Sleep::Deadline(m, _)) if *m == n),
                    Action::EndOfTrack => {
                        item.setEnabled(player.track.is_some() && !player.paused);
                        matches!(&*sleep, Some(Sleep::Track { .. }))
                    }
                    Action::Close | Action::Minimize => {
                        // У окна без рамки performClose: и performMiniaturize: недоступны.
                        unsafe { item.setTarget(if state.key_window { Some(self) } else { None }) };
                        false
                    }
                    Action::Edit(..) => {
                        // У поля Slint нет NSTextView. В нативных полях оставляем цепочку NSResponder.
                        unsafe { item.setTarget(if state.editing { Some(self) } else { None }) };
                        false
                    }
                    _ => false,
                };
                item.setState(checked as isize);
            }
        }

        #[unsafe(method(menuWillOpen:))]
        fn will_open(&self, menu: &NSMenu) {
            let Some(main) = current() else { return };
            if std::ptr::eq(menu, &*main.devices) {
                // В menuWillOpen: AppKit запрещает менять пункты. Результат применит tick.
                main.request_devices();
                main.redraw.set(true);
            }
        }
    }

    impl MainMenuTarget {
        #[unsafe(method(activate:))]
        fn activate(&self, sender: &NSMenuItem) {
            activate_item(sender);
        }

        #[unsafe(method(performClose:))]
        fn close(&self, sender: &NSMenuItem) { activate_item(sender); }
        #[unsafe(method(performMiniaturize:))]
        fn minimize(&self, sender: &NSMenuItem) { activate_item(sender); }
        #[unsafe(method(undo:))]
        fn undo(&self, sender: &NSMenuItem) { activate_item(sender); }
        #[unsafe(method(redo:))]
        fn redo(&self, sender: &NSMenuItem) { activate_item(sender); }
        #[unsafe(method(cut:))]
        fn cut(&self, sender: &NSMenuItem) { activate_item(sender); }
        #[unsafe(method(copy:))]
        fn copy_text(&self, sender: &NSMenuItem) { activate_item(sender); }
        #[unsafe(method(paste:))]
        fn paste(&self, sender: &NSMenuItem) { activate_item(sender); }
        #[unsafe(method(selectAll:))]
        fn select_all(&self, sender: &NSMenuItem) { activate_item(sender); }

        #[unsafe(method(refreshDevices:))]
        fn refresh(&self, _: &NSMenuItem) { refresh_devices(); }

        #[unsafe(method(transfer:))]
        fn transfer(&self, sender: &NSMenuItem) {
            let id = sender.representedObject().and_then(|v| v.downcast_ref::<NSString>().map(ToString::to_string));
            transfer(sender.tag(), id);
        }
    }
);

fn activate_item(sender: &NSMenuItem) {
    let Some(main) = current() else { return };
    let Some(&action) = main.actions.get(sender.tag().wrapping_sub(1) as usize) else { return };
    match action {
        Action::Sleep(0) => *main.sleep.borrow_mut() = None,
        Action::Sleep(min) => {
            let deadline = Instant::now() + Duration::from_secs(min * 60);
            *main.sleep.borrow_mut() = Some(Sleep::Deadline(min, deadline));
        }
        Action::EndOfTrack => {
            let state = main.player.state();
            let crossfade = (main.state)().crossfade;
            let near_end = Sleep::near_end(&state, crossfade);
            let request = (main.play_request)();
            *main.sleep.borrow_mut() = state.track.map(|track| Sleep::Track { id: track.id, request, crossfade, near_end });
        }
        Action::Play => nowplaying::dispatch(main.play_event.get()),
        Action::Next => nowplaying::dispatch(MediaEvent::Next),
        Action::Prev => nowplaying::dispatch(MediaEvent::Prev),
        Action::Repeat(Repeat::All) | Action::Shuffle if main.player.state().source.station().is_some() => {}
        Action::Repeat(mode) => main.player.send(Cmd::Repeat(mode)),
        _ => {
            let dispatch = main.dispatch;
            let _ = slint::invoke_from_event_loop(move || dispatch(action));
        }
    }
}

fn item(menu: &NSMenu, title: &str, action: Option<Sel>, key: &str) -> Retained<NSMenuItem> {
    unsafe {
        menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    }
}

fn submenu(parent: &NSMenu, title: &str) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(parent.mtm()), &NSString::from_str(title));
    item(parent, title, None, "").setSubmenu(Some(&menu));
    menu
}

pub(crate) fn install(
    player: Player,
    dispatch: fn(Action),
    drain_transport: fn(),
    play_request: fn() -> u64,
    state: fn() -> WindowState,
    token: fn() -> Option<String>,
    session: fn() -> u64,
) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    let target: Retained<MainMenuTarget> = unsafe { msg_send![MainMenuTarget::alloc(mtm), init] };
    let mut actions = Vec::new();
    let mut add = |menu: &NSMenu, title: &str, key: &str, action: Action| {
        let selector = match action {
            Action::Close => sel!(performClose:),
            Action::Minimize => sel!(performMiniaturize:),
            Action::Edit('z', false) => sel!(undo:),
            Action::Edit('z', true) => sel!(redo:),
            Action::Edit('x', _) => sel!(cut:),
            Action::Edit('c', _) => sel!(copy:),
            Action::Edit('v', _) => sel!(paste:),
            Action::Edit('a', _) => sel!(selectAll:),
            _ => sel!(activate:),
        };
        let entry = item(menu, title, Some(selector), key);
        actions.push(action);
        entry.setTag(actions.len() as isize);
        if !matches!(action, Action::Edit(..) | Action::Close | Action::Minimize) {
            unsafe { entry.setTarget(Some(&target)) };
        }
        if matches!(action, Action::Next | Action::Prev) {
            entry.setKeyEquivalentModifierMask(Flags::Command | Flags::Option);
        } else if matches!(action, Action::Edit(_, true)) {
            entry.setKeyEquivalentModifierMask(Flags::Command | Flags::Shift);
        }
    };
    let separator = |menu: &NSMenu| menu.addItem(&NSMenuItem::separatorItem(mtm));
    let bar = NSMenu::new(mtm);
    let program = submenu(&bar, "Яндекс Музыка RS");
    item(&program, "О программе Яндекс Музыка RS", Some(sel!(orderFrontStandardAboutPanel:)), "");
    separator(&program);
    add(&program, "Настройки…", ",", Action::Settings);
    separator(&program);
    app.setServicesMenu(Some(&submenu(&program, "Службы")));
    separator(&program);
    item(&program, "Скрыть Яндекс Музыка RS", Some(sel!(hide:)), "h");
    item(&program, "Скрыть остальные", Some(sel!(hideOtherApplications:)), "h")
        .setKeyEquivalentModifierMask(Flags::Command | Flags::Option);
    item(&program, "Показать все", Some(sel!(unhideAllApplications:)), "");
    separator(&program);
    item(&program, "Завершить Яндекс Музыка RS", Some(sel!(terminate:)), "q");

    let file = submenu(&bar, "Файл");
    add(&file, "Открыть ссылку из буфера обмена", "l", Action::Clipboard);
    add(&file, "Закрыть окно", "w", Action::Close);
    let edit = submenu(&bar, "Правка");
    add(&edit, "Отменить", "z", Action::Edit('z', false));
    add(&edit, "Повторить", "z", Action::Edit('z', true));
    separator(&edit);
    for (name, key) in [("Вырезать", 'x'), ("Скопировать", 'c'), ("Вставить", 'v'), ("Выбрать всё", 'a')]
    {
        add(&edit, name, &key.to_string(), Action::Edit(key, false));
    }
    separator(&edit);
    add(&edit, "Поиск", "f", Action::Search);

    let play = submenu(&bar, "Воспроизведение");
    add(&play, "Играть", "p", Action::Play);
    add(&play, "Следующий трек", "\u{f703}", Action::Next);
    add(&play, "Предыдущий трек", "\u{f702}", Action::Prev);
    separator(&play);
    add(&play, "Нравится", "", Action::Like);
    let repeat = submenu(&play, "Повтор");
    for (title, mode) in [("Выключен", Repeat::Off), ("Все треки", Repeat::All), ("Один трек", Repeat::One)]
    {
        add(&repeat, title, "", Action::Repeat(mode));
    }
    add(&play, "Перемешивание", "", Action::Shuffle);
    separator(&play);
    let devices = submenu(&play, "Где играет");
    let sleep = submenu(&play, "Таймер сна");
    for (title, min) in [("15 мин", 15), ("30 мин", 30), ("45 мин", 45), ("1 час", 60), ("2 часа", 120)]
    {
        add(&sleep, title, "", Action::Sleep(min));
    }
    add(&sleep, "До конца трека", "", Action::EndOfTrack);
    separator(&sleep);
    add(&sleep, "Отменить таймер", "", Action::Sleep(0));

    let window = submenu(&bar, "Окно");
    add(&window, "Свернуть", "m", Action::Minimize);
    add(&window, "Показать главное окно", "", Action::Show);
    separator(&window);
    add(&window, "Назад", "[", Action::Back);
    add(&window, "Вперёд", "]", Action::Forward);
    add(&window, "Очередь", "", Action::Queue);
    separator(&window);
    add(&window, "Мини-плеер", "", Action::Mini);
    add(&window, "Поверх остальных окон", "", Action::OnTop);
    add(&window, "Мини-плеер на всех рабочих столах", "", Action::AllSpaces);
    separator(&window);
    item(&window, "Перейти в полноэкранный режим", Some(sel!(toggleFullScreen:)), "f")
        .setKeyEquivalentModifierMask(Flags::Command | Flags::Control);
    for menu in [&play, &sleep, &repeat, &devices, &window, &edit, &file] {
        menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    }
    for menu in [&play, &sleep, &repeat, &devices, &window] {
        menu.setAutoenablesItems(false);
    }
    let main = Rc::new(Menu {
        target,
        actions,
        play_event: Cell::new(MediaEvent::Play),
        player,
        dispatch,
        drain_transport,
        play_request,
        state,
        token,
        session,
        devices,
        list: RefCell::new(Devices::new(session())),
        redraw: Cell::new(false),
        sleep: RefCell::default(),
    });
    MENU.set(Some(main.clone()));
    main.draw_devices();
    app.setMainMenu(Some(&bar));
}

pub(super) fn remove() {
    if let Some(main) = MENU.take() {
        let app = NSApplication::sharedApplication(main.target.mtm());
        app.setServicesMenu(None);
        app.setMainMenu(None);
    }
}

pub(super) struct Devices {
    session: u64,
    pub(super) generation: isize,
    pub(super) rows: Vec<Device>,
    pending: Option<mpsc::Receiver<Res<Vec<Device>>>>,
    transfer: Option<mpsc::Receiver<Res<()>>>,
    error: Option<&'static str>,
}

impl Devices {
    fn new(session: u64) -> Self {
        Self { session, generation: 0, rows: Vec::new(), pending: None, transfer: None, error: None }
    }

    fn loaded(&mut self, rows: Vec<Device>) {
        // Поколения не переиспользуются при повторном входе в аккаунт.
        thread_local! { static GENERATION: Cell<isize> = const { Cell::new(0) }; }
        self.generation = GENERATION.get().wrapping_add(1);
        GENERATION.set(self.generation);
        self.rows = rows;
        self.error = None;
    }

    pub(super) fn ready(&self) -> bool {
        self.generation != 0 && !self.busy() && self.error.is_none()
    }

    fn accepts(&self, generation: isize, id: Option<&str>) -> bool {
        self.ready() && self.generation == generation && id.is_none_or(|id| self.rows.iter().any(|d| d.id == id))
    }

    pub(super) fn busy(&self) -> bool {
        self.pending.is_some() || self.transfer.is_some()
    }

    pub(super) fn label(&self) -> &'static str {
        if self.pending.is_some() {
            "Загрузка…"
        } else if self.transfer.is_some() {
            "Переключение…"
        } else {
            self.error.unwrap_or("Обновить список")
        }
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (Option<&str>, &str, &'static str, bool)> {
        let ready = self.ready();
        let local = (None, "Этот Mac", "laptopcomputer", ready && !self.rows.iter().any(|d| d.active));
        std::iter::once(local).chain(self.rows.iter().map(move |d| {
            let icon = match d.kind.as_str() {
                "Компьютер" | "Браузер" => "desktopcomputer",
                "Телевизор" => "tv",
                "Часы" => "applewatch",
                "Умная колонка" => "hifispeaker",
                _ => "iphone",
            };
            (Some(d.id.as_str()), d.title.as_str(), icon, ready && d.active)
        }))
    }
}

impl Menu {
    fn draw_devices(&self) {
        let list = self.list.borrow();
        self.devices.removeAllItems();
        for (id, name, icon, active) in list.entries() {
            let entry = item(&self.devices, name, Some(sel!(transfer:)), "");
            unsafe {
                entry.setTarget(Some(&self.target));
                if let Some(id) = id {
                    entry.setRepresentedObject(Some(&NSString::from_str(id)));
                }
            }
            entry.setImage(menubar::symbol(icon, name).as_deref());
            entry.setState(active as isize);
            entry.setTag(list.generation);
            entry.setEnabled(list.ready());
        }
        self.devices.addItem(&NSMenuItem::separatorItem(self.target.mtm()));
        let refresh = item(&self.devices, list.label(), Some(sel!(refreshDevices:)), "");
        unsafe { refresh.setTarget(Some(&self.target)) };
        refresh.setEnabled(!list.busy());
        menubar::draw_devices(&list);
    }

    fn request_devices(&self) {
        let mut list = self.list.borrow_mut();
        if list.session != (self.session)() {
            *list = Devices::new((self.session)());
        }
        if list.busy() {
            return;
        }
        let Some(token) = (self.token)() else {
            list.error = Some("Войдите в аккаунт");
            return;
        };
        let (tx, rx) = mpsc::channel();
        list.pending = Some(rx);
        let _ = std::thread::Builder::new().name("ynison-devices".into()).spawn(move || {
            let _ = tx.send(ynison::devices(&token, &ynison::device_id()));
        });
    }
}

pub(super) fn refresh_devices() {
    if let Some(main) = current() {
        main.request_devices();
        main.draw_devices();
    }
}

pub(super) fn transfer(generation: isize, id: Option<String>) {
    let Some(main) = current() else { return };
    let mut list = main.list.borrow_mut();
    if !list.accepts(generation, id.as_deref()) || list.session != (main.session)() {
        return;
    }
    let (tx, rx) = mpsc::channel();
    list.transfer = Some(rx);
    main.player.send(Cmd::TransferDevice(
        id,
        Box::new(move |result| {
            let _ = tx.send(result);
        }),
    ));
    drop(list);
    main.draw_devices();
}

// Таймер Now Playing работает и во время отслеживания NSMenu, когда Slint ждёт закрытия меню.
pub(super) fn tick(state: &Shared) {
    let Some(main) = current() else { return };
    if main.redraw.replace(false) {
        main.draw_devices();
    }
    (main.drain_transport)();
    let action = main.sleep.borrow_mut().as_mut().map(|timer| timer.poll(state, (main.play_request)()));
    if matches!(action, Some(SleepAction::Pause | SleepAction::Cancel)) {
        main.sleep.take();
        if action == Some(SleepAction::Pause) {
            nowplaying::dispatch(MediaEvent::Pause);
            (main.drain_transport)();
        }
    }
    let mut list = main.list.borrow_mut();
    if list.session != (main.session)() {
        *list = Devices::new((main.session)());
    } else if let Some(rx) = &list.pending {
        match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Ok(Ok(rows)) => list.loaded(rows),
            _ => list.error = Some("Ошибка загрузки · Обновить список"),
        }
        list.pending = None;
    } else if let Some(rx) = &list.transfer {
        let result = rx.try_recv();
        if matches!(result, Err(mpsc::TryRecvError::Empty)) {
            return;
        }
        list.transfer = None;
        if matches!(result, Ok(Ok(()))) {
            drop(list);
            refresh_devices();
            return;
        }
        list.error = Some("Ошибка перевода · Обновить список");
    } else {
        return;
    }
    drop(list);
    main.draw_devices();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleep_distinguishes_end_from_pause_seek_and_next() {
        use SleepAction::*;
        let mut state = Shared::default();
        state.track = yamusic_core::api::parse_track(&serde_json::json!({"id": 1, "title": "A"}));
        state.playing = true;
        state.duration = 90.0;
        let mut sleep = Sleep::Track { id: "1".into(), request: 7, crossfade: Duration::ZERO, near_end: false };
        state.position = 84.8;
        assert!(Sleep::near_end(&state, Duration::from_secs(5)));
        assert!(!Sleep::near_end(&state, Duration::ZERO));
        state.position = 89.8;
        assert_eq!(sleep.poll(&state, 7), Wait);
        state.paused = true;
        state.playing = false;
        assert_eq!(sleep.poll(&state, 7), Cancel);
        state.paused = false;
        state.playing = true;
        state.position = 0.1;
        assert_eq!(sleep.poll(&state, 7), Wait);
        state.track.as_mut().unwrap().id = "2".into();
        assert_eq!(sleep.poll(&state, 7), Cancel);
        state.track.as_mut().unwrap().id = "1".into();
        state.position = 89.8;
        assert_eq!(sleep.poll(&state, 7), Wait);
        state.repeat = Repeat::One;
        assert_eq!(sleep.poll(&state, 7), Pause);
        state.track.as_mut().unwrap().id = "2".into();
        assert_eq!(sleep.poll(&state, 8), Cancel);
        assert_eq!(sleep.poll(&state, 7), Pause);
    }

    #[test]
    fn only_a_current_successful_list_allows_transfer() {
        let mut list = Devices::new(1);
        assert!(!list.entries().next().unwrap().3);
        list.loaded(vec![]);
        let old = list.generation;
        assert!(list.entries().next().unwrap().3);
        assert!(list.accepts(old, None));
        list.pending = Some(mpsc::channel().1);
        assert!(!list.accepts(old, None));
        list.pending = None;
        list.error = Some("Ошибка");
        assert!(!list.entries().next().unwrap().3);
        assert!(!list.accepts(old, None));
        list.loaded(vec![]);
        assert!(!list.accepts(old, None));
        assert!(!list.accepts(list.generation, Some("a")));
        list.loaded(vec![Device {
            id: "a".into(),
            title: "Phone".into(),
            kind: "Android".into(),
            active: true,
        }]);
        assert!(list.accepts(list.generation, Some("a")));
        let active: Vec<_> = list.entries().filter(|row| row.3).map(|row| row.0).collect();
        assert_eq!(active, [Some("a")]);
        list.transfer = Some(mpsc::channel().1);
        assert!(!list.accepts(list.generation, Some("a")));
    }
}
