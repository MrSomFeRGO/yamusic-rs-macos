//! Автопауза при переходе с наушников на встроенные динамики Mac.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use yamusic_core::player::Player;

use super::{nowplaying, MediaEvent};

// AudioObjectPropertyAddress и селекторы из AudioHardware{,Base}.h.
#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

const fn address(selector: &[u8; 4], scope: &[u8; 4]) -> Address {
    Address { selector: u32::from_be_bytes(*selector), scope: u32::from_be_bytes(*scope), element: 0 }
}

const SYSTEM: u32 = 1;
const DEFAULT_OUTPUT: Address = address(b"dOut", b"glob");
const JACK: Address = address(b"jack", b"outp");
const SOURCE: Address = address(b"ssrc", b"outp");
const ALIVE: Address = address(b"livn", b"glob");
const STREAMS: Address = address(b"stm#", b"outp");
const TERMINAL: Address = address(b"term", b"glob");
const DEVICE_PROPERTIES: [&Address; 4] = [&JACK, &SOURCE, &ALIVE, &STREAMS];
const RETRY: Duration = Duration::from_millis(200);

type Listener = extern "C" fn(u32, u32, *const Address, *mut c_void) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectHasProperty(id: u32, property: *const Address) -> u8;
    fn AudioObjectGetPropertyDataSize(
        id: u32,
        property: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        id: u32,
        property: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        value: *mut c_void,
    ) -> i32;
    fn AudioObjectAddPropertyListener(
        id: u32,
        property: *const Address,
        listener: Listener,
        data: *mut c_void,
    ) -> i32;
    fn AudioObjectRemovePropertyListener(
        id: u32,
        property: *const Address,
        listener: Listener,
        data: *mut c_void,
    ) -> i32;
}

fn read(id: u32, property: &Address) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(id, property, 0, ptr::null(), &mut size, ptr::from_mut(&mut value).cast())
    };
    (status == 0 && size == 4).then_some(value)
}

fn supported(id: u32, property: &Address) -> bool {
    unsafe { AudioObjectHasProperty(id, property) != 0 }
}

fn read_array(id: u32, property: &Address) -> Option<Vec<u32>> {
    let mut size = 0;
    let status = unsafe { AudioObjectGetPropertyDataSize(id, property, 0, ptr::null(), &mut size) };
    if status != 0 || size % 4 != 0 {
        return None;
    }
    let mut values = vec![0u32; (size / 4) as usize];
    if size != 0 {
        let capacity = size;
        let status = unsafe {
            AudioObjectGetPropertyData(id, property, 0, ptr::null(), &mut size, values.as_mut_ptr().cast())
        };
        if status != 0 || size > capacity || size % 4 != 0 {
            return None;
        }
        values.truncate((size / 4) as usize);
    }
    Some(values)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Headphones,
    Speakers,
    Missing,
    Other,
}

fn headphones(value: u32) -> bool {
    matches!(value, 0x0302 | 0x0402) || matches!(&value.to_be_bytes(), b"hdph" | b"hdpn")
}

fn route(id: u32) -> Option<Route> {
    if id == 0 || read(id, &ALIVE)? == 0 {
        return None;
    }
    let transport = read(id, &address(b"tran", b"glob"))?;
    let builtin = transport == u32::from_be_bytes(*b"bltn");
    // У старых Mac один выход меняет источник при подключении штекера.
    if builtin && supported(id, &JACK) {
        return Some(if read(id, &JACK)? == 0 { Route::Speakers } else { Route::Headphones });
    }
    if supported(id, &SOURCE) && read_array(id, &SOURCE)?.into_iter().any(headphones) {
        return Some(Route::Headphones);
    }
    let streams = read_array(id, &STREAMS)?;
    if streams.is_empty() {
        return None;
    }
    let mut known_terminal = false;
    for stream in streams {
        if supported(stream, &TERMINAL) {
            let terminal = read(stream, &TERMINAL)?;
            if headphones(terminal) {
                return Some(Route::Headphones);
            }
            known_terminal |= terminal != 0;
        }
    }
    Some(if builtin {
        Route::Speakers
    } else if !known_terminal && matches!(&transport.to_be_bytes(), b"blue" | b"blea") {
        Route::Headphones
    } else {
        Route::Other
    })
}

impl Route {
    fn lost_headphones(self, next: Self) -> bool {
        self == Self::Headphones && matches!(next, Self::Speakers | Self::Missing)
    }
}

struct Watch {
    player: Player,
    output: u32,
    route: Route,
    retry_at: Option<Instant>,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

static CHANGED: AtomicBool = AtomicBool::new(false);

// CoreAudio вызывает listener на своём потоке. Не передаём ему указатель на Watch:
// запоздавшее уведомление после remove() безопасно игнорируется.
extern "C" fn changed(_: u32, _: u32, _: *const Address, _: *mut c_void) -> i32 {
    if !CHANGED.swap(true, Ordering::AcqRel) {
        let _ = slint::invoke_from_event_loop(check);
    }
    0
}

// При открытом NSMenu основной цикл Slint ждёт. В этом режиме помогает таймер Now Playing.
pub(super) fn check() {
    let changed = CHANGED.swap(false, Ordering::AcqRel);
    WATCH.with_borrow_mut(|watch| {
        let Some(watch) = watch else { return };
        let now = Instant::now();
        let retry = watch.retry_at.is_some_and(|at| now >= at);
        if !changed && !retry {
            return;
        }
        let output = read(SYSTEM, &DEFAULT_OUTPUT);
        let next = match output.and_then(route) {
            Some(route) => route,
            None if retry => Route::Missing,
            None => {
                // Серия уведомлений dOut/livn при переключении профиля Bluetooth — одна попытка.
                if watch.retry_at.is_none() {
                    watch.retry_at = Some(now + RETRY);
                    slint::Timer::single_shot(RETRY, check);
                }
                return;
            }
        };
        watch.retry_at = None;
        let output = output.unwrap_or(watch.output);
        if output != watch.output {
            listen(watch.output, false);
            listen(output, true);
            watch.output = output;
        }
        if watch.route.lost_headphones(next) && !watch.player.state().paused {
            nowplaying::dispatch(MediaEvent::Pause);
        }
        watch.route = next;
    });
}

fn listen(id: u32, enable: bool) {
    if id == 0 {
        return;
    }
    for property in DEVICE_PROPERTIES {
        // Набор поддерживаемых свойств зависит от устройства.
        unsafe {
            if enable {
                AudioObjectAddPropertyListener(id, property, changed, ptr::null_mut());
            } else {
                AudioObjectRemovePropertyListener(id, property, changed, ptr::null_mut());
            }
        }
    }
}

pub(super) fn install(player: Player) {
    remove();
    let status = unsafe { AudioObjectAddPropertyListener(SYSTEM, &DEFAULT_OUTPUT, changed, ptr::null_mut()) };
    if status != 0 {
        yamusic_core::config::log(format!("CoreAudio: нет подписки на смену выхода ({status})"));
        return;
    }
    WATCH.set(Some(Watch { player, output: 0, route: Route::Missing, retry_at: None }));
    CHANGED.store(true, Ordering::Release);
    check();
}

pub(super) fn remove() {
    if let Some(watch) = WATCH.take() {
        unsafe {
            AudioObjectRemovePropertyListener(SYSTEM, &DEFAULT_OUTPUT, changed, ptr::null_mut());
        }
        listen(watch.output, false);
    }
}

#[test]
fn only_pause_when_headphones_are_lost() {
    use Route::*;
    assert!(Headphones.lost_headphones(Speakers));
    assert!(Headphones.lost_headphones(Missing));
    for (from, to) in [
        (Speakers, Speakers),
        (Other, Speakers),
        (Headphones, Headphones),
        (Speakers, Headphones),
        (Headphones, Other),
        (Missing, Speakers),
    ] {
        assert!(!from.lost_headphones(to));
    }
}

#[test]
fn headphone_terminals_and_sources() {
    for value in [0x0302, 0x0402, u32::from_be_bytes(*b"hdph"), u32::from_be_bytes(*b"hdpn")] {
        assert!(headphones(value));
    }
    assert!(!headphones(u32::from_be_bytes(*b"spkr")));
}
