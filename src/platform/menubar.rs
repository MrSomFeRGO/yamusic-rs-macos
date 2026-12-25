//! Мини-плеер в строке меню macOS.

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBox, NSBoxType, NSButton, NSCellImagePosition, NSColor,
    NSControl, NSControlSize, NSEvent, NSEventMask,
    NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSImage, NSImageScaling,
    NSImageSymbolConfiguration, NSImageView, NSLineBreakMode, NSMenu, NSMenuItem, NSPopover, NSPopoverBehavior,
    NSPopoverDelegate, NSStatusBar, NSStatusBarButton, NSStatusItem, NSTextAlignment, NSTextField,
    NSTitlePosition, NSTrackingArea, NSTrackingAreaOptions, NSVariableStatusItemLength, NSView,
    NSViewController,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSData, NSDictionary, NSNotification, NSObject, NSObjectProtocol,
    NSPoint, NSPointInRect, NSRect, NSRectEdge, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString,
    NSTimer, ns_string,
};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::time::Instant;
use yamusic_core::fmt::mmss;

use super::{main_menu, MediaEvent, nowplaying};

const MENU_WIDTH: f64 = 288.0;
const HEIGHT: f64 = 220.0;
const ROW: f64 = 28.0;
const SEEK_WIDTH: f64 = 180.0;
const KNOB_RADIUS: f64 = 4.0;
const TRACK_WIDTH: f64 = SEEK_WIDTH - 2.0 * KNOB_RADIUS;
const ACTIONS: [MediaEvent; 6] = [
    MediaEvent::Prev,
    MediaEvent::PlayPause,
    MediaEvent::Next,
    MediaEvent::Like,
    MediaEvent::Raise,
    MediaEvent::Quit,
];

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct MenuTarget;

    unsafe impl NSObjectProtocol for MenuTarget {}

    unsafe impl NSPopoverDelegate for MenuTarget {
        #[unsafe(method(popoverWillShow:))]
        fn popover_will_show(&self, _: &NSNotification) {
            BAR.with(|bar| {
                let mut bar = bar.borrow_mut();
                let Some(bar) = bar.as_mut() else { return };
                bar.stop_tracking();
                bar.draw_position();
                // Transient обрабатывает клики в нашем приложении. В фоне следим
                // также за кликами, которые WindowServer отправляет другим приложениям.
                let mtm = self.mtm();
                let button = bar.item.button(mtm);
                let outside = RcBlock::new(move |event: NonNull<NSEvent>| {
                    // Событие остаётся живым до завершения блока.
                    let event = unsafe { event.as_ref() };
                    let location = event.locationInWindow();
                    let screen_point = event
                        .window(mtm)
                        .map_or(location, |window| window.convertPointToScreen(location));
                    // Повторный клик по значку обрабатывает toggle.
                    if button
                        .as_ref()
                        .and_then(|button| button.window())
                        .is_some_and(|window| NSPointInRect(screen_point, window.frame()))
                    {
                        return;
                    }
                    close_popover();
                });
                bar.outside_clicks = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
                    NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown,
                    &outside,
                );
            });
        }

        #[unsafe(method(popoverDidShow:))]
        fn popover_did_show(&self, _: &NSNotification) {
            let window = BAR.with(|bar| {
                let mut bar = bar.borrow_mut();
                let bar = bar.as_mut()?;
                bar.update_timer();
                bar.actions[0].window()
            });
            if let Some(window) = window {
                window.setAcceptsMouseMovedEvents(true);
                window.makeKeyWindow();
            }
        }

        #[unsafe(method(popoverDidClose:))]
        fn popover_did_close(&self, _: &NSNotification) {
            BAR.with(|bar| {
                if let Some(bar) = bar.borrow_mut().as_mut() {
                    bar.stop_tracking();
                    bar.collapse();
                }
            });
        }
    }

    impl MenuTarget {
        #[unsafe(method(toggle:))]
        fn toggle(&self, button: &NSStatusBarButton) {
            let Some(popover) = BAR.with(|bar| bar.borrow().as_ref().map(|bar| bar.popover.clone())) else {
                return;
            };
            if popover.isShown() {
                unsafe { popover.performClose(None) };
            } else {
                popover.showRelativeToRect_ofView_preferredEdge(button.bounds(), button, NSRectEdge::MinY);
            }
        }

        #[unsafe(method(volumeChanged:))]
        fn volume_changed(&self, slider: &NSControl) {
            let volume = slider.doubleValue() as f32 / 100.0;
            let callback = BAR.with_borrow(|bar| {
                let bar = bar.as_ref()?;
                bar.show_volume(slider.doubleValue().round() as i32);
                Some(bar.on_event.clone())
            });
            if let Some(callback) = callback {
                callback(MediaEvent::Volume(volume));
            }
        }

        #[unsafe(method(toggleDevices:))]
        fn toggle_devices(&self, _: &NSButton) {
            let expand = BAR.with_borrow_mut(|bar| {
                let Some(bar) = bar else { return false };
                if bar.devices.isHidden() {
                    bar.devices.setHidden(false);
                    bar.pill.setTitle(ns_string!("Где играет ▴"));
                    bar.pill.set_hover(true);
                    true
                } else {
                    bar.collapse();
                    false
                }
            });
            if expand { main_menu::refresh_devices(); }
        }

        #[unsafe(method(selectDevice:))]
        fn select_device(&self, sender: &NSButton) {
            if sender.tag() == -1 {
                main_menu::refresh_devices();
                return;
            }
            let choice = BAR.with_borrow(|bar| {
                let row = bar.as_ref()?.device_rows.iter().find(|row| std::ptr::eq(&*row.button, sender))?;
                Some((row.generation, row.id.clone()))
            });
            if let Some((generation, id)) = choice {
                main_menu::transfer(generation, id);
            }
        }

        #[unsafe(method(activate:))]
        fn activate(&self, sender: &AnyObject) {
            let tag = if let Some(button) = sender.downcast_ref::<NSButton>() {
                button.tag()
            } else if let Some(item) = sender.downcast_ref::<NSMenuItem>() {
                item.tag()
            } else {
                return;
            };
            let Some(&event) = ACTIONS.get(tag as usize) else { return };
            if matches!(event, MediaEvent::Like) {
                // Пункт Dock сохраняет подпись до закрытия меню, даже если трек уже сменился.
                let dock = sender.downcast_ref::<NSMenuItem>().is_some();
                let (current, _) = nowplaying::dock_state();
                let valid = BAR.with(|bar| {
                    let bar = bar.borrow();
                    let Some(bar) = bar.as_ref() else { return false };
                    let shown = if dock { &bar.dock_track } else { &bar.shown_track };
                    shown.is_some() && shown == &current
                });
                if !valid {
                    return;
                }
            }
            // На macOS 14+ кооперативная активация срабатывает только синхронно внутри клика.
            if matches!(event, MediaEvent::Raise) {
                let app = NSApplication::sharedApplication(self.mtm());
                if objc2::available!(macos = 14) {
                    app.activate();
                } else {
                    #[allow(deprecated)]
                    app.activateIgnoringOtherApps(true);
                }
            }
            let callback = BAR.with(|bar| bar.borrow().as_ref().map(|bar| bar.on_event.clone()));
            if matches!(event, MediaEvent::Raise | MediaEvent::Quit) {
                close_popover();
            }
            if let Some(callback) = callback {
                callback(event);
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    struct ActionButton;

    impl ActionButton {
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _: &NSEvent) {
            self.set_hover(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _: &NSEvent) {
            self.set_hover(false);
        }
    }
);

impl ActionButton {
    fn set_hover(&self, hovered: bool) {
        if let Some(layer) = self.layer() {
            let background = hovered.then(|| NSColor::selectedContentBackgroundColor().CGColor());
            layer.setBackgroundColor(background.as_deref());
        }
        let tint = if hovered {
            NSColor::alternateSelectedControlTextColor()
        } else {
            NSColor::labelColor()
        };
        let font = NSFont::systemFontOfSize(12.0);
        let keys = unsafe { [NSForegroundColorAttributeName, NSFontAttributeName] };
        let attributes = NSDictionary::from_slices(
            &keys,
            &[tint.as_ref() as &AnyObject, font.as_ref() as &AnyObject],
        );
        let title = unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &self.title(),
                Some(&attributes),
            )
        };
        self.setAttributedTitle(&title);
        self.setAlignment(NSTextAlignment::Center);
        self.setContentTintColor(Some(&tint));
    }
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    struct SeekView;

    impl SeekView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            hit.map(|_| Retained::from(&**self))
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.seek(event, true, false);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.seek(event, false, false);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.seek(event, false, true);
        }
    }
);

impl SeekView {
    fn seek(&self, event: &NSEvent, start: bool, finish: bool) {
        let x = self.convertPoint_fromView(event.locationInWindow(), None).x;
        let action = BAR.with(|bar| {
            let bar = bar.borrow();
            let bar = bar.as_ref()?;
            let mut position = bar.position.get();
            if position.duration <= 0.0 || (!start && bar.drag.get().is_none()) {
                return None;
            }
            // Между сменой трека в плеере и следующим обновлением панели проходит до 250 мс.
            if finish {
                let (current, _) = nowplaying::dock_state();
                if !same_track(bar.shown_track.as_ref(), current.as_ref()) {
                    bar.drag.set(None);
                    bar.draw_position();
                    return None;
                }
            }
            let seconds =
                ((x - KNOB_RADIUS) / TRACK_WIDTH).clamp(0.0, 1.0) as f32 * position.duration;
            bar.drag.set((!finish).then_some(seconds));
            if finish {
                position.seconds = seconds;
                position.at = Instant::now();
                bar.position.set(position);
            }
            bar.draw_position();
            finish.then(|| (bar.on_event.clone(), MediaEvent::Seek(seconds)))
        });
        if let Some((callback, event)) = action {
            callback(event);
        }
    }
}

fn same_track(shown: Option<&(String, bool)>, current: Option<&(String, bool)>) -> bool {
    matches!((shown, current), (Some((a, _)), Some((b, _))) if a == b)
}

#[derive(Clone, Copy)]
struct Position {
    at: Instant,
    seconds: f32,
    duration: f32,
    playing: bool,
}

// AppKit может доставить действие старой кнопки уже после перестройки списка.
struct DeviceRow {
    button: Retained<NSButton>,
    generation: isize,
    id: Option<String>,
}

struct MenuBar {
    item: Retained<NSStatusItem>,
    target: Retained<MenuTarget>,
    dock_menu: Option<Retained<NSMenu>>,
    dock_track: Option<(String, bool)>,
    shown_track: Option<(String, bool)>,
    popover: Retained<NSPopover>,
    actions: [Retained<ActionButton>; 2],
    slider: Retained<NSControl>,
    speaker: Retained<NSImageView>,
    shown_volume: Cell<i32>,
    pill: Retained<ActionButton>,
    devices: Retained<NSView>,
    device_rows: Vec<DeviceRow>,
    on_event: std::rc::Rc<dyn Fn(MediaEvent)>,
    timer: Option<Retained<NSTimer>>,
    outside_clicks: Option<Retained<AnyObject>>,
    cover: Retained<NSImageView>,
    placeholder: Option<Retained<NSImage>>,
    title: Retained<NSTextField>,
    artist: Retained<NSTextField>,
    buttons: [Retained<NSButton>; 4],
    fill: Retained<NSView>,
    knob: Retained<NSView>,
    elapsed: Retained<NSTextField>,
    duration: Retained<NSTextField>,
    position: Cell<Position>,
    drag: Cell<Option<f32>>,
    shown_second: Cell<u64>,
}

impl MenuBar {
    fn show_volume(&self, percent: i32) {
        let previous = self.shown_volume.replace(percent);
        if previous == percent {
            return;
        }
        if percent == 0 || previous <= 0 {
            let name = if percent == 0 { "speaker.slash.fill" } else { "speaker.wave.2.fill" };
            self.speaker.setImage(symbol(name, "Громкость").as_deref());
        }
        self.slider.setToolTip(Some(&NSString::from_str(&format!("Громкость {percent}%"))));
    }

    fn collapse(&mut self) {
        if self.devices.isHidden() { return; }
        self.devices.setHidden(true);
        self.device_rows.clear();
        self.pill.setTitle(ns_string!("Где играет ▾"));
        self.pill.set_hover(false);
        self.popover.setContentSize(NSSize::new(MENU_WIDTH, HEIGHT));
    }

    fn update_timer(&mut self) {
        if !self.popover.isShown() || !self.position.get().playing {
            if let Some(timer) = self.timer.take() {
                timer.invalidate();
            }
        } else if self.timer.is_none() {
            let handler = RcBlock::new(|_: NonNull<NSTimer>| {
                autoreleasepool(|_| BAR.with(|bar| {
                    if let Some(bar) = bar.borrow().as_ref() {
                        bar.draw_position();
                    }
                }));
            });
            self.timer = Some(unsafe {
                let timer = NSTimer::timerWithTimeInterval_repeats_block(0.05, true, &handler);
                NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                timer
            });
        }
    }

    fn stop_tracking(&mut self) {
        for button in &self.actions {
            button.set_hover(false);
        }
        if let Some(monitor) = self.outside_clicks.take() {
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        self.drag.set(None);
    }

    fn draw_position(&self) {
        let Position {
            at,
            seconds,
            duration,
            playing,
        } = self.position.get();
        let seconds = self
            .drag
            .get()
            .unwrap_or_else(|| {
                seconds
                    + if playing {
                        at.elapsed().as_secs_f32()
                    } else {
                        0.0
                    }
            })
            .clamp(0.0, duration);
        let width = if duration > 0.0 {
            f64::from(seconds / duration) * TRACK_WIDTH
        } else {
            0.0
        };
        self.fill.setFrameSize(NSSize::new(width, 3.0));
        self.knob.setFrameOrigin(NSPoint::new(width, 6.0));
        if self.shown_second.replace(seconds as u64) != seconds as u64 {
            self.elapsed
                .setStringValue(&NSString::from_str(&mmss(seconds)));
        }
        self.knob.setHidden(duration <= 0.0);
    }
}

thread_local! {
    static BAR: RefCell<Option<MenuBar>> = const { RefCell::new(None) };
}

fn close_popover() {
    let popover = BAR.with(|bar| bar.borrow().as_ref().map(|bar| bar.popover.clone()));
    if let Some(popover) = popover {
        unsafe { popover.performClose(None) };
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn rounded_fill(
    mtm: MainThreadMarker,
    frame: NSRect,
    radius: f64,
    color: &NSColor,
) -> Retained<NSBox> {
    let shape = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
    shape.setBoxType(NSBoxType::Custom);
    shape.setTitlePosition(NSTitlePosition::NoTitle);
    shape.setBorderWidth(0.0);
    shape.setCornerRadius(radius);
    shape.setFillColor(color);
    shape
}

pub(super) fn symbol(name: &str, description: &str) -> Option<Retained<NSImage>> {
    if !objc2::available!(macos = 11) {
        return None;
    }
    NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&NSString::from_str(description)),
    )
}

fn button_image(button: &NSButton, name: &str, description: &str, fallback: &str, tint: &NSColor) {
    let image = symbol(name, description).map(|image| {
        if objc2::available!(macos = 12) {
            let colors = NSArray::from_slice(&[tint]);
            let palette = NSImageSymbolConfiguration::configurationWithPaletteColors(&colors);
            if let Some(colored) = image.imageWithSymbolConfiguration(&palette) {
                colored.setTemplate(false);
                return colored;
            }
        }
        image
    });
    button.setContentTintColor(Some(tint));
    button.setTitle(&NSString::from_str(if image.is_some() {
        ""
    } else {
        fallback
    }));
    button.setImage(image.as_deref());
    button.setImagePosition(if image.is_some() {
        NSCellImagePosition::ImageOnly
    } else {
        NSCellImagePosition::NoImage
    });
    button.setToolTip(Some(&NSString::from_str(description)));
}

pub(super) fn install(on_event: impl Fn(MediaEvent) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    remove();
    let status_bar = NSStatusBar::systemStatusBar();
    let item = status_bar.statusItemWithLength(NSVariableStatusItemLength);
    let Some(button) = item.button(mtm) else {
        status_bar.removeStatusItem(&item);
        return;
    };
    let target: Retained<MenuTarget> = unsafe { msg_send![MenuTarget::alloc(mtm), init] };
    let fallback = || {
        NSImage::initWithData(
            NSImage::alloc(),
            &NSData::with_bytes(include_bytes!("../../packaging/icons/32.png")),
        )
    };
    if let Some(icon) = symbol("music.note", "Яндекс Музыка").or_else(fallback) {
        icon.setSize(NSSize::new(16.0, 16.0));
        icon.setTemplate(true);
        button.setImage(Some(&icon));
        button.setImagePosition(NSCellImagePosition::ImageOnly);
    }
    button.setToolTip(Some(ns_string!("Яндекс Музыка")));
    unsafe {
        button.setTarget(Some(&target));
        button.setAction(Some(sel!(toggle:)));
    }

    let root = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, MENU_WIDTH, HEIGHT));
    let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 36.0, MENU_WIDTH, HEIGHT - 36.0));
    view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
    root.addSubview(&view);
    let label_color = NSColor::labelColor();
    let secondary = NSColor::secondaryLabelColor();
    let muted_fill = NSColor::quaternaryLabelColor();

    let cover_frame = rect(12.0, 120.0, 52.0, 52.0);
    let cover_background = rounded_fill(mtm, cover_frame, 8.0, &muted_fill);
    view.addSubview(&cover_background);
    let cover = NSImageView::initWithFrame(NSImageView::alloc(mtm), cover_frame);
    cover.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    cover.setContentTintColor(Some(&secondary));
    cover.setWantsLayer(true);
    if let Some(layer) = cover.layer() {
        layer.setCornerRadius(8.0);
        layer.setMasksToBounds(true);
    }
    let placeholder = symbol("music.note", "Нет обложки").or_else(fallback);
    if let Some(icon) = &placeholder {
        icon.setSize(NSSize::new(18.0, 18.0));
    }
    view.addSubview(&cover);

    let label = |frame, color: &NSColor| {
        let field = NSTextField::labelWithString(ns_string!(""), mtm);
        field.setFrame(frame);
        field.setMaximumNumberOfLines(1);
        field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        field.setTextColor(Some(color));
        view.addSubview(&field);
        field
    };
    let title = label(rect(74.0, 147.0, 168.0, 19.0), &label_color);
    title.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
    let artist = label(rect(74.0, 127.0, 168.0, 17.0), &secondary);
    artist.setFont(Some(&NSFont::systemFontOfSize(11.0)));

    let seek: Retained<SeekView> = unsafe {
        msg_send![SeekView::alloc(mtm), initWithFrame: rect(54.0, 94.0, SEEK_WIDTH, 20.0)]
    };
    seek.setToolTip(Some(ns_string!("Перемотка")));
    let track = rounded_fill(
        mtm,
        rect(KNOB_RADIUS, 8.5, TRACK_WIDTH, 3.0),
        1.5,
        &muted_fill,
    );
    let fill = rounded_fill(mtm, rect(KNOB_RADIUS, 8.5, 0.0, 3.0), 1.5, &secondary);
    let knob = rounded_fill(
        mtm,
        rect(0.0, 6.0, 2.0 * KNOB_RADIUS, 2.0 * KNOB_RADIUS),
        KNOB_RADIUS,
        &label_color,
    );
    for part in [&track, &fill, &knob] {
        seek.addSubview(part);
    }
    view.addSubview(&seek);
    let elapsed = label(rect(12.0, 96.0, 40.0, 15.0), &secondary);
    let duration = label(rect(236.0, 96.0, 40.0, 15.0), &secondary);
    duration.setAlignment(NSTextAlignment::Right);
    let time_font: Retained<NSFont> = unsafe {
        msg_send![objc2::class!(NSFont), monospacedDigitSystemFontOfSize: 10.0_f64, weight: 0.0_f64]
    };
    for field in [&elapsed, &duration] {
        field.setFont(Some(&time_font));
        field.setStringValue(ns_string!("00:00"));
    }

    let configure_button = |button: &NSButton, tag| {
        button.setBordered(false);
        button.setTag(tag);
        unsafe {
            button.setTarget(Some(&target));
            button.setAction(Some(sel!(activate:)));
        }
        if tag < 4 {
            view.addSubview(button);
        } else {
            root.addSubview(button);
        }
    };
    let button = |tag, frame| {
        let button = NSButton::initWithFrame(NSButton::alloc(mtm), frame);
        configure_button(&button, tag);
        button
    };
    let play_frame = rect(124.0, 46.0, 40.0, 40.0);
    let play_background = rounded_fill(mtm, play_frame, 20.0, &muted_fill);
    view.addSubview(&play_background);
    let buttons = [
        button(0, rect(70.0, 49.0, 40.0, 34.0)),
        button(1, play_frame),
        button(2, rect(178.0, 49.0, 40.0, 34.0)),
        button(3, rect(246.0, 131.0, 30.0, 30.0)),
    ];
    if objc2::available!(macos = 11) {
        for (i, button) in buttons.iter().enumerate() {
            let size: f64 = if i == 1 { 18.0 } else { 16.0 };
            let config: Retained<NSImageSymbolConfiguration> = unsafe {
                msg_send![objc2::class!(NSImageSymbolConfiguration), configurationWithPointSize: size, weight: 0.4_f64]
            };
            button.setSymbolConfiguration(Some(&config));
        }
    }
    button_image(
        &buttons[0],
        "backward.fill",
        "Предыдущий трек",
        "◀◀",
        &label_color,
    );
    button_image(
        &buttons[2],
        "forward.fill",
        "Следующий трек",
        "▶▶",
        &label_color,
    );

    let speaker = NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(12.0, 8.0, 19.0, 20.0));
    speaker.setContentTintColor(Some(&secondary));
    view.addSubview(&speaker);
    // Включённых возможностей objc2-app-kit хватает для NSControl, его подкласс NSSlider
    // создаём через AppKit напрямую, как и NSScrollView ниже.
    let slider: Retained<NSControl> = unsafe {
        msg_send![objc2::class!(NSSlider), sliderWithValue: 0.0_f64, minValue: 0.0_f64,
            maxValue: 100.0_f64, target: &*target, action: sel!(volumeChanged:)]
    };
    slider.setControlSize(NSControlSize::Small);
    slider.setFrame(rect(36.0, 8.0, 135.0, 20.0));
    slider.setContinuous(true);
    view.addSubview(&slider);
    let pill_frame = rect(179.0, 6.0, 97.0, 24.0);
    view.addSubview(&rounded_fill(mtm, pill_frame, 12.0, &muted_fill));
    let pill: Retained<ActionButton> = unsafe {
        msg_send![ActionButton::alloc(mtm), initWithFrame: pill_frame]
    };
    pill.setTitle(ns_string!("Где играет ▾"));
    pill.setBordered(false);
    pill.setWantsLayer(true);
    if let Some(layer) = pill.layer() { layer.setCornerRadius(12.0); }
    pill.set_hover(false);
    unsafe {
        pill.setTarget(Some(&target));
        pill.setAction(Some(sel!(toggleDevices:)));
    }
    view.addSubview(&pill);
    let devices = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 36.0, MENU_WIDTH, 0.0));
    devices.setHidden(true);
    root.addSubview(&devices);
    let separator = NSBox::initWithFrame(NSBox::alloc(mtm), rect(12.0, 34.0, 264.0, 1.0));
    separator.setBoxType(NSBoxType::Separator);
    root.addSubview(&separator);
    let action_inset = 10.0;
    let action_height = 22.0;
    let quit_width = 64.0;
    let actions = [
        (
            4,
            ns_string!("Открыть"),
            rect(action_inset, 6.0, 92.0, action_height),
        ),
        (
            5,
            ns_string!("Выход"),
            rect(
                MENU_WIDTH - action_inset - quit_width,
                6.0,
                quit_width,
                action_height,
            ),
        ),
    ]
    .map(|(tag, text, frame)| {
        let action: Retained<ActionButton> = unsafe {
            msg_send![ActionButton::alloc(mtm), initWithFrame: frame]
        };
        configure_button(&action, tag);
        action.setWantsLayer(true);
        if let Some(layer) = action.layer() {
            layer.setCornerRadius(6.0);
        }
        action.setTitle(text);
        if tag == 4 {
            if let Some(icon) = symbol("arrow.up.right", "Открыть") {
                icon.setTemplate(true);
                icon.setSize(NSSize::new(12.0, 12.0));
                action.setImage(Some(&icon));
                action.setImagePosition(NSCellImagePosition::ImageRight);
                action.setImageHugsTitle(true);
            } else {
                action.setTitle(ns_string!("Открыть ↗"));
            }
        }
        action.set_hover(false);
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect;
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                action.bounds(),
                options,
                Some(&action),
                None,
            )
        };
        action.addTrackingArea(&area);
        action
    });

    let controller = NSViewController::new(mtm);
    controller.setView(&root);
    let popover = NSPopover::new(mtm);
    popover.setBehavior(NSPopoverBehavior::Transient);
    popover.setAnimates(false);
    // У AppKit нет публичной настройки стрелки. Проверяем селектор перед вызовом.
    let hide_anchor = sel!(setShouldHideAnchor:);
    if popover.respondsToSelector(hide_anchor) {
        unsafe { msg_send![&popover, setShouldHideAnchor: Bool::YES] }
    }
    popover.setContentViewController(Some(&controller));
    popover.setContentSize(root.frame().size);
    popover.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    BAR.with(|bar| {
        *bar.borrow_mut() = Some(MenuBar {
            item,
            target,
            dock_menu: None,
            dock_track: None,
            shown_track: None,
            popover,
            actions,
            slider,
            speaker,
            shown_volume: Cell::new(-1),
            pill,
            devices,
            device_rows: Vec::new(),
            on_event: std::rc::Rc::new(on_event),
            timer: None,
            outside_clicks: None,
            cover,
            placeholder,
            title,
            artist,
            buttons,
            fill: fill.into_super(),
            knob: knob.into_super(),
            elapsed,
            duration,
            position: Cell::new(Position {
                at: Instant::now(),
                seconds: 0.0,
                duration: 0.0,
                playing: false,
            }),
            drag: Cell::new(None),
            shown_second: Cell::new(0),
        })
    });
    update(None, None, "", false, false, None);
    update_position(0.0, 0.0, false, true);
}

pub(super) fn update_volume(volume: f32) {
    BAR.with_borrow(|bar| {
        let Some(bar) = bar else { return };
        let expected = (volume * 100.0).round() as i32;
        // Пока мышь нажата, значением владеет NSSlider. Каждый тик сверяем сам
        // ползунок, даже если движок после отпускания вернул тот же процент.
        if bar.slider.isHighlighted() {
            bar.show_volume(bar.slider.doubleValue().round() as i32);
        } else {
            if bar.slider.doubleValue() != expected as f64 {
                bar.slider.setDoubleValue(expected as f64);
            }
            bar.show_volume(expected);
        }
    });
}

pub(super) fn draw_devices(list: &main_menu::Devices) {
    BAR.with_borrow_mut(|bar| {
        let Some(bar) = bar else { return };
        if bar.devices.isHidden() {
            return;
        }
        let mtm = bar.target.mtm();
        let height = (list.rows.len() + 1) as f64 * ROW;
        let visible = height.min(ROW * 3.0);
        bar.devices.setSubviews(&NSArray::from_slice(&[]));
        bar.devices.setFrameSize(NSSize::new(MENU_WIDTH, visible + ROW));
        bar.device_rows.clear();
        let button = |title: &str, tag, frame| {
            let button = NSButton::initWithFrame(NSButton::alloc(mtm), frame);
            button.setBordered(false);
            button.setTag(tag);
            button.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            button.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            button.setTitle(&NSString::from_str(title));
            unsafe {
                button.setTarget(Some(&bar.target));
                button.setAction(Some(sel!(selectDevice:)));
            }
            button
        };
        let rows = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, 248.0, height));
        for (i, (id, name, icon, active)) in list.entries().enumerate() {
            let y = height - (i + 1) as f64 * ROW;
            let row = button(name, 0, rect(0.0, y, 225.0, ROW));
            row.setEnabled(list.ready());
            row.setImage(symbol(icon, name).as_deref());
            row.setImagePosition(NSCellImagePosition::ImageLeft);
            row.setAlignment(NSTextAlignment::Left);
            row.setToolTip(Some(&NSString::from_str(name)));
            rows.addSubview(&row);
            if active {
                let check = NSImageView::initWithFrame(
                    NSImageView::alloc(mtm),
                    rect(228.0, y + 5.0, 18.0, 18.0),
                );
                check.setImage(symbol("checkmark", "Активно").as_deref());
                check.setContentTintColor(Some(&NSColor::controlAccentColor()));
                rows.addSubview(&check);
            }
            bar.device_rows.push(DeviceRow {
                button: row,
                generation: list.generation,
                id: id.map(str::to_owned),
            });
        }
        let scroll: Retained<NSView> = unsafe {
            let alloc: objc2::rc::Allocated<NSView> = msg_send![objc2::class!(NSScrollView), alloc];
            let scroll: Retained<NSView> =
                msg_send![alloc, initWithFrame: rect(12.0, ROW, 264.0, visible)];
            let _: () = msg_send![&scroll, setDrawsBackground: Bool::NO];
            let _: () = msg_send![&scroll, setHasVerticalScroller: Bool::new(height > visible)];
            let _: () = msg_send![&scroll, setDocumentView: &*rows];
            scroll
        };
        rows.scrollPoint(NSPoint::new(0.0, height - visible));
        bar.devices.addSubview(&scroll);
        let refresh = button(list.label(), -1, rect(12.0, 0.0, 264.0, ROW));
        refresh.setEnabled(!list.busy());
        refresh.setContentTintColor(Some(&NSColor::controlAccentColor()));
        bar.devices.addSubview(&refresh);
        bar.popover.setContentSize(NSSize::new(MENU_WIDTH, HEIGHT + visible + ROW));
    });
}

pub(super) fn update(
    track_id: Option<&str>,
    title: Option<&str>,
    artist: &str,
    playing: bool,
    liked: bool,
    cover: Option<&NSImage>,
) {
    BAR.with(|bar| {
        let mut bar = bar.borrow_mut();
        let Some(bar) = bar.as_mut() else { return };
        bar.shown_track = track_id.map(|id| (id.to_owned(), liked));
        bar.title
            .setStringValue(&NSString::from_str(title.unwrap_or("Нет трека")));
        bar.artist.setStringValue(&NSString::from_str(artist));
        bar.cover.setImage(cover.or(bar.placeholder.as_deref()));
        let [prev, play, next, like] = &bar.buttons;
        for button in [prev, next, like] {
            button.setEnabled(title.is_some());
        }
        let play_tint = NSColor::labelColor();
        if playing {
            button_image(play, "pause.fill", "Пауза", "Ⅱ", &play_tint);
        } else {
            button_image(play, "play.fill", "Воспроизвести", "▶", &play_tint);
        }
        if liked {
            let tint = NSColor::systemRedColor();
            button_image(like, "heart.fill", "Убрать из любимых", "♥", &tint);
        } else {
            let tint = NSColor::secondaryLabelColor();
            button_image(like, "heart", "Добавить в любимые", "♡", &tint);
        }
    });
}

pub(super) fn update_position(seconds: f32, duration: f32, playing: bool, track_changed: bool) {
    BAR.with(|bar| {
        let mut bar = bar.borrow_mut();
        let Some(bar) = bar.as_mut() else { return };
        let duration = if duration.is_finite() {
            duration.max(0.0)
        } else {
            0.0
        };
        let seconds = if seconds.is_finite() { seconds } else { 0.0 };
        if bar.position.get().duration as u64 != duration as u64 {
            bar.duration
                .setStringValue(&NSString::from_str(&mmss(duration)));
        }
        bar.position.set(Position {
            at: Instant::now(),
            seconds,
            duration,
            playing,
        });
        if track_changed {
            bar.drag.set(None);
        }
        bar.update_timer();
        if bar.popover.isShown() {
            bar.draw_position();
        }
    });
}

pub(super) fn dock_menu(mtm: MainThreadMarker) -> Option<Retained<NSMenu>> {
    let (track, playing) = nowplaying::dock_state();
    let has_track = track.is_some();
    let liked = track.as_ref().is_some_and(|(_, liked)| *liked);
    BAR.with(|bar| {
        let mut bar = bar.borrow_mut();
        let bar = bar.as_mut()?;
        bar.dock_track = track;
        let menu = bar.dock_menu.get_or_insert_with(|| {
            let menu = NSMenu::new(mtm);
            menu.setAutoenablesItems(false);
            for (tag, title) in [
                (1, ns_string!("Воспроизвести")),
                (2, ns_string!("Следующий трек")),
                (0, ns_string!("Предыдущий трек")),
                (3, ns_string!("Нравится")),
                (4, ns_string!("Открыть окно")),
            ] {
                if tag == 4 {
                    menu.addItem(&NSMenuItem::separatorItem(mtm));
                }
                let item = unsafe {
                    menu.addItemWithTitle_action_keyEquivalent(title, Some(sel!(activate:)), ns_string!(""))
                };
                item.setTag(tag);
                unsafe { item.setTarget(Some(&bar.target)) };
            }
            menu
        });
        for item in menu.itemArray().iter() {
            match item.tag() {
                1 => item.setTitle(if playing { ns_string!("Пауза") } else { ns_string!("Воспроизвести") }),
                3 => {
                    item.setTitle(if liked { ns_string!("Убрать лайк") } else { ns_string!("Нравится") });
                    item.setEnabled(has_track);
                }
                _ => {}
            }
        }
        Some(menu.clone())
    })
}

pub fn active() -> bool {
    BAR.with(|bar| bar.borrow().is_some())
}

pub(super) fn remove() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if let Some(mut bar) = BAR.with(|bar| bar.borrow_mut().take()) {
        bar.stop_tracking();
        if let Some(menu) = bar.dock_menu.take() {
            menu.removeAllItems();
        }
        bar.popover.setDelegate(None);
        bar.popover.close();
        if let Some(button) = bar.item.button(mtm) {
            unsafe { button.setTarget(None) };
        }
        NSStatusBar::systemStatusBar().removeStatusItem(&bar.item);
    }
}

#[cfg(test)]
#[test]
fn seek_requires_the_displayed_track_but_ignores_likes() {
    let shown = (String::from("a"), false);
    assert!(same_track(Some(&shown), Some(&(String::from("a"), true))));
    assert!(!same_track(Some(&shown), Some(&(String::from("b"), false))));
    assert!(!same_track(Some(&shown), None));
    assert!(!same_track(None, None));
}
